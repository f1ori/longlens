/* rdp/session.rs
 *
 * Copyright 2026 Florian Richter
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! RDP session driven by the IronRDP client engine on a dedicated worker
//! thread.
//!
//! The engine ([`RdpClient`]) connects, follows server redirections and
//! restores sessions that issued an auto-reconnect cookie. The worker
//! translates between it and the GTK side, and starts new connections, with
//! a countdown, when the engine gives up on an interrupted session.
//!
//! The worker runs a single-threaded Tokio runtime. The GTK side talks to it
//! through [`Session`], which queues commands, and receives [`SessionEvent`]s
//! over an async channel.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc as std_mpsc};
use std::time::Duration;

use ironrdp_client::config::{ClipboardType, ConfigBuilder, Destination};
use ironrdp_client::h264::H264DecoderFactory;
use ironrdp_client::output_channel::{OutputEventReceiver, output_channel};
use ironrdp_client::rdp::{
    AutoReconnectDecision, RdpClient, RdpInputEvent, RdpInputSender, RdpOutputEvent,
};
use ironrdp_cliprdr::backend::ClipboardMessage;
use ironrdp_cliprdr::pdu::{ClipboardFormatId, FileContentsFlags, FileContentsRequest};
use ironrdp_connector::{ConnectorError, ConnectorErrorKind, sspi};
use ironrdp_displaycontrol::pdu::MonitorLayoutEntry;
use ironrdp_egfx::decode::{DecoderResult, YuvMatrix};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_session::GracefulDisconnectReason;
use secrecy::{ExposeSecret, SecretString};
use smallvec::smallvec;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use super::certificate::{self, CertificateInfo, KnownHosts};
use super::cliprdr::{BackendFactory as ClipboardBackendFactory, ClipboardState, LocalClipboard};
use super::ffmpeg::FfmpegH264Decoder;
use super::framebuffer::Framebuffer;

#[derive(Debug)]
pub struct SessionConfig {
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub password: SecretString,
    /// File remembering accepted server certificates.
    pub known_hosts: PathBuf,
    pub width: u32,
    pub height: u32,
    pub desktop_scale: u32,
}

#[derive(Debug, Clone)]
pub struct CertificateDetails {
    pub host: String,
    pub port: u16,
    pub host_mismatch: bool,
    pub current: CertificateInfo,
    /// The certificate trusted so far, if the server now presents another one.
    pub previous: Option<CertificateInfo>,
}

#[derive(Debug, Clone, Copy)]
pub enum CertificateDecision {
    Reject,
    TrustPermanently,
    TrustOnce,
}

#[derive(Debug, Clone)]
pub struct LocalClipboardFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub is_directory: bool,
}

#[derive(Debug, Clone)]
pub struct RemoteClipboardFile {
    pub name: String,
    pub size: u64,
    pub is_directory: bool,
}

#[derive(Debug)]
pub enum SessionEvent {
    /// The framebuffer changed. Not sent again until
    /// [`Framebuffer::acknowledge`] is called.
    FrameReady,
    Cursor {
        data: Vec<u8>,
        width: u32,
        height: u32,
        hotspot_x: u32,
        hotspot_y: u32,
    },
    CursorHidden,
    CursorDefault,
    /// Whether the server currently accepts resize requests.
    DisplayControl(bool),
    ClipboardText(String),
    ClipboardRemoteTextAvailable,
    ClipboardRemoteFilesAvailable,
    ClipboardRemoteFiles(Vec<RemoteClipboardFile>),
    ClipboardRemoteFileContents {
        stream_id: u32,
        data: Vec<u8>,
    },
    CertificateRequest {
        details: CertificateDetails,
        response: std_mpsc::SyncSender<CertificateDecision>,
    },
    ConnectionFailure(ConnectionError),
    /// The transport died. The worker keeps the session alive and starts
    /// trying to restore it; `can_restore_session` tells whether the server
    /// issued an auto-reconnect cookie, i.e. whether a successful attempt
    /// reattaches to the existing session rather than opening a new one.
    Interrupted {
        detail: String,
        can_restore_session: bool,
    },
    /// Waiting before the next attempt. `attempt` is the number of attempts
    /// made so far.
    ReconnectCountdown {
        attempt: u32,
        seconds_left: u32,
    },
    /// `attempt` is in progress right now.
    ReconnectAttempt {
        attempt: u32,
    },
    /// The session is live again.
    Reconnected,
    Terminated(TerminationReason),
}

#[derive(Debug)]
pub enum TerminationReason {
    /// We asked for it: the disconnect button, an abort or the watchdog.
    Local,
    /// The server ended the session: logoff, kick, idle timeout.
    Remote,
    /// Gave up after an unrecoverable failure while trying to reconnect.
    Lost(ConnectionError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The server rejected the username or password.
    Credentials,
    /// The account may not log on remotely.
    AccessDenied,
    /// The user did not accept the server certificate.
    CertificateRejected,
    /// Authentication failed for a reason that retrying will not fix, such
    /// as a Kerberos or protocol error.
    Authentication,
    /// Network problems and everything else.
    Other,
}

#[derive(Debug)]
pub struct ConnectionError {
    pub kind: ErrorKind,
    pub message: String,
}

impl ConnectionError {
    fn other(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Other,
            message: message.into(),
        }
    }

    /// Credential, authorisation and certificate failures will not fix
    /// themselves, so they end a reconnect cycle instead of prolonging it.
    pub fn is_recoverable(&self) -> bool {
        self.kind == ErrorKind::Other
    }
}

impl From<ConnectorError> for ConnectionError {
    fn from(error: ConnectorError) -> Self {
        let kind = match error.kind() {
            ConnectorErrorKind::AccessDenied => ErrorKind::AccessDenied,
            ConnectorErrorKind::Credssp(error) => credssp_error_kind(error),
            _ => ErrorKind::Other,
        };
        Self {
            kind,
            message: error_chain(&error),
        }
    }
}

/// Classifies a CredSSP failure. Only network trouble is worth retrying:
/// repeating a rejected logon could lock the account.
fn credssp_error_kind(error: &sspi::Error) -> ErrorKind {
    use sspi::credssp::NStatusCode as Status;

    // The status the server reported, if it rejected the logon itself.
    match error.nstatus {
        Some(Status::WRONG_PASSWORD)
        | Some(Status::LOGON_FAILURE)
        | Some(Status::NO_SUCH_USER)
        | Some(Status::INVALID_ACCOUNT_NAME) => return ErrorKind::Credentials,
        Some(Status::ACCOUNT_DISABLED)
        | Some(Status::ACCOUNT_LOCKED_OUT)
        | Some(Status::ACCOUNT_RESTRICTION)
        | Some(Status::INVALID_LOGON_HOURS)
        | Some(Status::INVALID_WORKSTATION)
        | Some(Status::LOGON_NOT_GRANTED)
        | Some(Status::LOGON_TYPE_NOT_GRANTED)
        | Some(Status::PASSWORD_EXPIRED)
        | Some(Status::PASSWORD_MUST_CHANGE)
        | Some(Status::CTX_LOGON_DISABLED) => return ErrorKind::AccessDenied,
        Some(Status::NO_LOGON_SERVERS)
        | Some(Status::IO_TIMEOUT)
        | Some(Status::TRANSACTION_TIMED_OUT) => return ErrorKind::Other,
        _ => {}
    }
    match error.error_type {
        sspi::ErrorKind::LogonDenied | sspi::ErrorKind::NoCredentials => ErrorKind::Credentials,
        // I/O errors and an unreachable KDC.
        sspi::ErrorKind::InternalError | sspi::ErrorKind::NoAuthenticatingAuthority => {
            ErrorKind::Other
        }
        _ => ErrorKind::Authentication,
    }
}

/// Formats an error with all its sources, which is where IronRDP keeps the
/// useful part ("TCP connect: connection refused").
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !message.contains(&cause_text) {
            message.push_str(": ");
            message.push_str(&cause_text);
        }
        source = cause.source();
    }
    message
}

#[derive(Debug)]
enum SessionCommand {
    Key {
        scancode: u32,
        pressed: bool,
    },
    Unicode {
        code: u16,
        pressed: bool,
    },
    Mouse {
        flags: u16,
        x: u16,
        y: u16,
    },
    Resize {
        width: u32,
        height: u32,
        desktop_scale: u32,
    },
    ClipboardSetText(String),
    ClipboardSetFiles(Vec<LocalClipboardFile>),
    ClipboardRequestText,
    ClipboardRequestFiles,
    ClipboardUnlockRemoteFiles,
    ClipboardRequestFileSize {
        stream_id: u32,
        index: u32,
    },
    ClipboardRequestFileContents {
        stream_id: u32,
        index: u32,
        offset: u64,
        size: u32,
    },
    Disconnect,
    /// Cut a reconnect countdown short.
    ReconnectNow,
}

struct Shared {
    output: async_channel::Sender<SessionEvent>,
    /// Set as soon as a shutdown is requested, so that the connection loss
    /// that follows is not mistaken for a network problem.
    stopping: AtomicBool,
    /// Flipped to `true` by [`Session::abort`] to cut any pending network
    /// operation short.
    aborted: watch::Sender<bool>,
    next_stream_id: AtomicU32,
    /// Input side of the running engine, if any.
    client: Mutex<Option<RdpInputSender>>,
    framebuffer: Mutex<Framebuffer>,
}

impl Shared {
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn aborted(&self) -> bool {
        *self.aborted.borrow()
    }

    fn set_client(&self, client: Option<RdpInputSender>) {
        if let Ok(mut current) = self.client.lock() {
            // Checked under the lock, so that an abort cannot slip in between.
            if self.aborted()
                && let Some(client) = &client
            {
                client.request_close();
            }
            *current = client;
        }
    }

    fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        self.framebuffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn emit(&self, event: SessionEvent) {
        let _ = self.output.send(event).await;
    }
}

#[derive(Clone)]
pub struct Session {
    shared: Arc<Shared>,
    commands: mpsc::UnboundedSender<SessionCommand>,
}

impl Session {
    pub fn spawn(
        config: SessionConfig,
        output: async_channel::Sender<SessionEvent>,
    ) -> Option<Self> {
        let shared = Arc::new(Shared {
            output,
            stopping: AtomicBool::new(false),
            aborted: watch::channel(false).0,
            next_stream_id: AtomicU32::new(1),
            client: Mutex::default(),
            framebuffer: Mutex::default(),
        });
        let (commands, receiver) = mpsc::unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .inspect_err(|error| warn!("Could not create the RDP runtime: {error}"))
            .ok()?;
        let worker = Worker::new(shared.clone(), config, receiver);
        std::thread::Builder::new()
            .name("longlens-rdp".into())
            .spawn(move || runtime.block_on(worker.run()))
            .inspect_err(|error| warn!("Could not start the RDP worker: {error}"))
            .ok()?;
        Some(Self { shared, commands })
    }

    fn send(&self, command: SessionCommand) {
        let _ = self.commands.send(command);
    }

    /// Locks the framebuffer. The worker cannot update it meanwhile.
    pub fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        self.shared.framebuffer()
    }

    pub fn send_key(&self, scancode: u32, pressed: bool) {
        self.send(SessionCommand::Key { scancode, pressed });
    }

    pub fn send_unicode(&self, code: u16, pressed: bool) {
        self.send(SessionCommand::Unicode { code, pressed });
    }

    pub fn send_mouse(&self, flags: u16, x: u16, y: u16) {
        self.send(SessionCommand::Mouse { flags, x, y });
    }

    pub fn resize(&self, width: u32, height: u32, desktop_scale: u32) {
        self.send(SessionCommand::Resize {
            width,
            height,
            desktop_scale,
        });
    }

    pub fn set_clipboard_text(&self, text: String) {
        self.send(SessionCommand::ClipboardSetText(text));
    }

    pub fn set_clipboard_files(&self, files: Vec<LocalClipboardFile>) {
        self.send(SessionCommand::ClipboardSetFiles(files));
    }

    pub fn request_clipboard_text(&self) {
        self.send(SessionCommand::ClipboardRequestText);
    }

    pub fn request_clipboard_files(&self) {
        info!("Requesting remote clipboard file descriptor list");
        self.send(SessionCommand::ClipboardRequestFiles);
    }

    pub fn unlock_remote_clipboard_files(&self) {
        self.send(SessionCommand::ClipboardUnlockRemoteFiles);
    }

    pub fn request_clipboard_file_size(&self, stream_id: u32, index: u32) {
        info!(stream_id, index, "Requesting remote clipboard file size");
        self.send(SessionCommand::ClipboardRequestFileSize { stream_id, index });
    }

    pub fn request_clipboard_file_contents(
        &self,
        stream_id: u32,
        index: u32,
        offset: u64,
        size: u32,
    ) {
        info!(
            stream_id,
            index, offset, size, "Requesting remote clipboard file content range"
        );
        self.send(SessionCommand::ClipboardRequestFileContents {
            stream_id,
            index,
            offset,
            size,
        });
    }

    /// Whether both handles refer to the same session.
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    pub fn next_stream_id(&self) -> u32 {
        self.shared.next_stream_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn disconnect(&self) {
        self.shared.stopping.store(true, Ordering::Release);
        self.send(SessionCommand::Disconnect);
    }

    /// Stops the worker as soon as possible, from any thread.
    pub fn abort(&self) {
        self.shared.stopping.store(true, Ordering::Release);
        self.shared.aborted.send_replace(true);
        if let Ok(client) = self.shared.client.lock()
            && let Some(client) = client.as_ref()
        {
            client.request_close();
        }
    }

    pub fn reconnect_now(&self) {
        self.send(SessionCommand::ReconnectNow);
    }
}

/// How one run of the session engine ended.
enum Outcome {
    /// The session is over for good.
    Ended(TerminationReason),
    /// The engine could not connect.
    Failed(ConnectionError),
    /// The active session broke down; a new connection may restore it.
    Interrupted(ConnectionError),
}

/// Cookie-based reconnects the engine tries before the worker falls back to
/// new connections. Their delays stay below the engine's 30 second limit for
/// answering [`RdpOutputEvent::AutoReconnecting`].
const AUTO_RECONNECT_ATTEMPTS: u32 = 4;

/// Delays between reconnect attempts, in seconds. The last entry repeats for
/// every further attempt, so the cycle continues until the user ends it.
const RETRY_DELAYS: [u32; 6] = [2, 5, 10, 20, 30, 60];

fn retry_delay(attempt: u32) -> u32 {
    RETRY_DELAYS[(attempt as usize).min(RETRY_DELAYS.len() - 1)]
}

/// Asks the user about server certificates the system does not trust.
///
/// The engine calls it synchronously during the TLS handshake, on the
/// worker thread, which waits for the dialog on the GTK side.
struct CertificateCheck {
    shared: Arc<Shared>,
    known_hosts: KnownHosts,
    /// Fingerprint the user trusted for this session only.
    trusted_once: Mutex<Option<String>>,
    /// Set when the user turned a certificate down, which the engine only
    /// reports as a failed TLS handshake.
    rejected: AtomicBool,
    port: u16,
}

impl CertificateCheck {
    fn verify(&self, der: &[u8], endpoint: &str, error: &str) -> bool {
        use x509_cert::der::Decode as _;

        let certificate = match x509_cert::Certificate::from_der(der) {
            Ok(certificate) => certificate,
            Err(error) => {
                warn!(%error, "Could not parse the server certificate");
                return false;
            }
        };
        let (host, port) = split_endpoint(endpoint, self.port);
        let current = CertificateInfo::from(&certificate);
        if self
            .trusted_once
            .lock()
            .ok()
            .as_deref()
            .and_then(Option::as_ref)
            == Some(&current.fingerprint)
        {
            return true;
        }
        let known = self.known_hosts.get(&host, port);
        if known
            .as_ref()
            .is_some_and(|known| known.fingerprint == current.fingerprint)
        {
            return true;
        }

        info!(%endpoint, %error, "Asking the user about the server certificate");
        let details = certificate::details(&host, port, &certificate, known);
        let (response, receiver) = std_mpsc::sync_channel(1);
        if self
            .shared
            .output
            .send_blocking(SessionEvent::CertificateRequest { details, response })
            .is_err()
        {
            return false;
        }
        // Keep noticing an abort while the user makes up their mind.
        let decision = loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(decision) => break decision,
                Err(std_mpsc::RecvTimeoutError::Timeout) if !self.shared.aborted() => {}
                Err(_) => break CertificateDecision::Reject,
            }
        };
        match decision {
            CertificateDecision::Reject => {
                self.rejected.store(true, Ordering::Release);
                false
            }
            CertificateDecision::TrustOnce => {
                if let Ok(mut trusted_once) = self.trusted_once.lock() {
                    *trusted_once = Some(current.fingerprint);
                }
                true
            }
            CertificateDecision::TrustPermanently => {
                self.known_hosts.remember(&host, port, &certificate);
                true
            }
        }
    }
}

/// Splits the engine's `host:port` endpoint, which brackets IPv6 addresses.
fn split_endpoint(endpoint: &str, default_port: u16) -> (String, u16) {
    match endpoint.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => (
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned(),
            port.parse().unwrap_or(default_port),
        ),
        _ => (endpoint.to_owned(), default_port),
    }
}

struct Worker {
    shared: Arc<Shared>,
    config: SessionConfig,
    commands: mpsc::UnboundedReceiver<SessionCommand>,
    commands_open: bool,
    clipboard: Arc<Mutex<ClipboardState>>,
    certificates: Arc<CertificateCheck>,
    /// Attempts made in the running reconnect cycle; `None` while connected.
    reconnecting: Option<u32>,
    /// The server has no Display Control, so a resize costs a reconnection.
    no_display_control: bool,
}

impl Worker {
    fn new(
        shared: Arc<Shared>,
        config: SessionConfig,
        commands: mpsc::UnboundedReceiver<SessionCommand>,
    ) -> Self {
        let certificates = Arc::new(CertificateCheck {
            shared: shared.clone(),
            known_hosts: KnownHosts::new(config.known_hosts.clone()),
            trusted_once: Mutex::default(),
            rejected: AtomicBool::new(false),
            port: config.port,
        });
        Self {
            shared,
            config,
            commands,
            commands_open: true,
            clipboard: Arc::default(),
            certificates,
            reconnecting: None,
            no_display_control: false,
        }
    }

    async fn run(mut self) {
        loop {
            match self.run_engine().await {
                Outcome::Ended(reason) => {
                    self.shared.emit(SessionEvent::Terminated(reason)).await;
                    return;
                }
                Outcome::Failed(error) if self.reconnecting.is_none() => {
                    warn!(error = %error.message, "Could not connect");
                    let event = if self.shared.stopping() {
                        SessionEvent::Terminated(TerminationReason::Local)
                    } else {
                        SessionEvent::ConnectionFailure(error)
                    };
                    self.shared.emit(event).await;
                    return;
                }
                Outcome::Failed(error) | Outcome::Interrupted(error)
                    if self.reconnecting.is_some() =>
                {
                    if self.shared.stopping() {
                        self.shared
                            .emit(SessionEvent::Terminated(TerminationReason::Local))
                            .await;
                        return;
                    }
                    if !error.is_recoverable() {
                        self.shared
                            .emit(SessionEvent::Terminated(TerminationReason::Lost(error)))
                            .await;
                        return;
                    }
                    warn!(detail = %error.message, "Reconnect attempt failed");
                }
                Outcome::Failed(error) | Outcome::Interrupted(error) => {
                    self.start_reconnecting(error.message, false).await;
                }
            }

            let attempt = self.reconnecting.unwrap_or(0);
            if !self.wait_for_retry(attempt).await {
                self.shared
                    .emit(SessionEvent::Terminated(TerminationReason::Local))
                    .await;
                return;
            }
            self.reconnecting = Some(attempt + 1);
            self.shared
                .emit(SessionEvent::ReconnectAttempt {
                    attempt: attempt + 1,
                })
                .await;
        }
    }

    async fn start_reconnecting(&mut self, detail: String, can_restore_session: bool) {
        warn!(
            %detail,
            can_restore_session, "RDP session interrupted; trying to reconnect"
        );
        self.reconnecting = Some(0);
        self.shared
            .emit(SessionEvent::Interrupted {
                detail,
                can_restore_session,
            })
            .await;
        self.shared.emit(SessionEvent::DisplayControl(false)).await;
    }

    /// Runs the session engine for one connection, including the redirections
    /// and cookie-based reconnects it handles by itself.
    async fn run_engine(&mut self) -> Outcome {
        let config = match self.engine_config() {
            Ok(config) => config,
            Err(error) => return Outcome::Failed(ConnectionError::other(format!("{error:#}"))),
        };
        let (output_sender, mut output) = output_channel(64);
        let client = RdpClient::new(config, output_sender)
            .with_auto_reconnect(AUTO_RECONNECT_ATTEMPTS)
            .with_desktop_updates();
        let input = client.input_sender();
        let client = client.with_cliprdr_backend_factory(Box::new(ClipboardBackendFactory {
            state: self.clipboard.clone(),
            output: self.shared.output.clone(),
            messages: input.clone(),
        }));
        self.shared.set_client(Some(input.clone()));
        self.certificates.rejected.store(false, Ordering::Release);

        let ((), outcome) = tokio::join!(client.run(), self.pump(&input, &mut output));
        self.shared.set_client(None);
        outcome
    }

    fn engine_config(&self) -> anyhow::Result<ironrdp_client::config::Config> {
        use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
        use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
        use ironrdp_pdu::rdp::client_info::{CompressionType, PerformanceFlags};

        let (width, height) =
            MonitorLayoutEntry::adjust_display_size(self.config.width, self.config.height);
        let certificates = self.certificates.clone();
        let h264 = h264_decoder_factory();
        let mut builder = ConfigBuilder::new()
            .with_destination(Destination::from_parts(
                self.config.hostname.clone(),
                self.config.port,
            ))
            .with_username(self.config.username.clone())
            .with_password(self.config.password.expose_secret())
            .with_client_build(0)
            .with_client_dir(String::new())
            .with_client_name(gtk::glib::host_name().to_string())
            .with_platform(MajorPlatformType::UNIX)
            .with_keyboard_type(KeyboardType::IBM_ENHANCED)
            .with_keyboard_subtype(0)
            .with_keyboard_functional_keys_count(12)
            .with_keyboard_layout(0)
            .with_connection_type(ConnectionType::Lan)
            .with_desktop_width(width as u16)
            .with_desktop_height(height as u16)
            .with_desktop_scale_factor(self.config.desktop_scale)
            .with_autologon(true)
            .with_performance_flags(
                PerformanceFlags::ENABLE_FONT_SMOOTHING
                    | PerformanceFlags::ENABLE_DESKTOP_COMPOSITION,
            )
            .with_compression_type(Some(CompressionType::K64))
            .with_server_pointer(true)
            .with_pointer_software_rendering(false)
            .with_clipboard(ClipboardType::Enable)
            .with_sound(true)
            .with_audio_capture(false)
            .with_graphics_pipeline(true)
            .with_h264_decoder(h264)
            .with_certificate_validation(ironrdp_tls::CertificateValidation::Strict)
            .with_certificate_validation_callback(Arc::new(move |der, endpoint, error| {
                certificates.verify(der, endpoint, error)
            }));
        if !self.config.domain.is_empty() {
            builder = builder.with_domain(self.config.domain.clone());
        }
        builder.build()
    }

    /// Relays engine events and session commands until the engine stops.
    async fn pump(&mut self, input: &RdpInputSender, output: &mut OutputEventReceiver) -> Outcome {
        let mut outcome = None;
        loop {
            tokio::select! {
                event = output.recv() => match event {
                    Some(event) => {
                        if let Some(result) = self.handle_event(input, event).await {
                            outcome.get_or_insert(result);
                        }
                    }
                    // The engine has stopped and dropped its sender.
                    None => break,
                },
                command = self.commands.recv(), if self.commands_open => match command {
                    Some(command) => self.handle_command(input, command),
                    None => {
                        // Every handle on the session is gone.
                        self.commands_open = false;
                        input.request_close();
                    }
                },
            }
        }
        outcome.unwrap_or(Outcome::Ended(TerminationReason::Local))
    }

    /// Translates an engine event, returning how the engine run ended once
    /// it says so.
    async fn handle_event(
        &mut self,
        input: &RdpInputSender,
        event: RdpOutputEvent,
    ) -> Option<Outcome> {
        match event {
            RdpOutputEvent::Connected => {
                info!("Connected");
                if self.reconnecting.take().is_some() {
                    self.shared.emit(SessionEvent::Reconnected).await;
                }
                // The engine defers resizes until Display Control is up.
                self.shared
                    .emit(SessionEvent::DisplayControl(!self.no_display_control))
                    .await;
            }
            RdpOutputEvent::DesktopUpdate(update) => {
                let (pixels, width, height, region) = update.into_parts();
                let announce =
                    self.shared
                        .framebuffer()
                        .apply(&pixels, width.get(), height.get(), &region);
                if announce {
                    self.shared.emit(SessionEvent::FrameReady).await;
                }
            }
            RdpOutputEvent::PointerDefault => self.shared.emit(SessionEvent::CursorDefault).await,
            RdpOutputEvent::PointerHidden => self.shared.emit(SessionEvent::CursorHidden).await,
            RdpOutputEvent::PointerBitmap(pointer) => {
                self.shared
                    .emit(SessionEvent::Cursor {
                        data: pointer.bitmap_data.clone(),
                        width: pointer.width.into(),
                        height: pointer.height.into(),
                        hotspot_x: pointer.hotspot_x.into(),
                        hotspot_y: pointer.hotspot_y.into(),
                    })
                    .await;
            }
            RdpOutputEvent::DisplayResizeFallback(reason) => {
                // The engine reconnects with the new size instead; further
                // resizes would each cost a reconnection, so stop asking.
                info!(
                    ?reason,
                    "Display Control is not available; reconnecting with the new size"
                );
                self.no_display_control = true;
                self.shared.emit(SessionEvent::DisplayControl(false)).await;
            }
            RdpOutputEvent::ServerRedirected { target } => {
                info!(%target, "Server redirected the connection");
                self.no_display_control = false;
                self.shared.emit(SessionEvent::DisplayControl(false)).await;
            }
            RdpOutputEvent::AutoReconnecting { response, .. } => {
                if self.reconnecting.is_none() {
                    self.start_reconnecting("The connection was lost.".into(), true)
                        .await;
                }
                let attempt = self.reconnecting.unwrap_or(0);
                if !self.wait_for_retry(attempt).await {
                    // Dropping the response stops the engine's reconnect.
                    input.request_close();
                    return Some(Outcome::Ended(TerminationReason::Local));
                }
                self.reconnecting = Some(attempt + 1);
                self.shared
                    .emit(SessionEvent::ReconnectAttempt {
                        attempt: attempt + 1,
                    })
                    .await;
                let _ = response.send(AutoReconnectDecision::Continue);
            }
            RdpOutputEvent::AutoReconnected => {
                info!("Restored the session");
                self.reconnecting = None;
                self.shared.emit(SessionEvent::Reconnected).await;
                self.shared
                    .emit(SessionEvent::DisplayControl(!self.no_display_control))
                    .await;
            }
            RdpOutputEvent::ConnectionFailure(error) => {
                let mut error = ConnectionError::from(error);
                if self.certificates.rejected.load(Ordering::Acquire) {
                    error = ConnectionError {
                        kind: ErrorKind::CertificateRejected,
                        message: "The server certificate was not accepted.".into(),
                    };
                }
                return Some(Outcome::Failed(error));
            }
            RdpOutputEvent::Terminated(Ok(reason)) => {
                info!(%reason, "Session terminated");
                return Some(Outcome::Ended(match reason {
                    _ if self.shared.stopping() => TerminationReason::Local,
                    GracefulDisconnectReason::UserInitiated => TerminationReason::Local,
                    _ => TerminationReason::Remote,
                }));
            }
            RdpOutputEvent::Terminated(Err(error)) => {
                if self.shared.stopping() {
                    return Some(Outcome::Ended(TerminationReason::Local));
                }
                return Some(Outcome::Interrupted(ConnectionError::other(error_chain(
                    &error,
                ))));
            }
            RdpOutputEvent::LogonError(info) => info!(?info, "Logon notification"),
            other => debug!(?other, "Ignoring session output"),
        }
        None
    }

    fn handle_command(&mut self, input: &RdpInputSender, command: SessionCommand) {
        match command {
            SessionCommand::Key { scancode, pressed } => {
                let mut flags = KeyboardFlags::empty();
                if !pressed {
                    flags |= KeyboardFlags::RELEASE;
                }
                if scancode & 0x100 != 0 {
                    flags |= KeyboardFlags::EXTENDED;
                }
                if scancode & 0x200 != 0 {
                    flags |= KeyboardFlags::EXTENDED1;
                }
                send_input(
                    input,
                    FastPathInputEvent::KeyboardEvent(flags, scancode as u8),
                );
            }
            SessionCommand::Unicode { code, pressed } => {
                let flags = if pressed {
                    KeyboardFlags::empty()
                } else {
                    KeyboardFlags::RELEASE
                };
                send_input(input, FastPathInputEvent::UnicodeKeyboardEvent(flags, code));
            }
            SessionCommand::Mouse { flags, x, y } => {
                send_input(
                    input,
                    FastPathInputEvent::MouseEvent(mouse_pdu(flags, x, y)),
                );
            }
            SessionCommand::Resize {
                width,
                height,
                desktop_scale,
            } => {
                let (width, height) = MonitorLayoutEntry::adjust_display_size(width, height);
                // Used as the initial size of new connections.
                self.config.width = width;
                self.config.height = height;
                self.config.desktop_scale = desktop_scale;
                let event = RdpInputEvent::Resize {
                    width: width as u16,
                    height: height as u16,
                    scale_factor: desktop_scale,
                    physical_size: None,
                };
                if let Err(error) = input.try_send(event) {
                    warn!(%error, "Dropping a resize request");
                }
            }
            SessionCommand::ClipboardSetText(text) => {
                self.set_local_clipboard(input, LocalClipboard::Text(text));
            }
            SessionCommand::ClipboardSetFiles(files) => {
                self.set_local_clipboard(input, LocalClipboard::Files(files));
            }
            SessionCommand::ClipboardRequestText => send_clipboard(
                input,
                ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT),
            ),
            SessionCommand::ClipboardRequestFiles => {
                let format = self
                    .clipboard
                    .lock()
                    .ok()
                    .and_then(|state| state.remote_file_list_format);
                match format {
                    Some(format) => {
                        send_clipboard(input, ClipboardMessage::SendInitiatePaste(format));
                    }
                    None => warn!("Remote clipboard does not offer files"),
                }
            }
            // IronRDP releases the lock itself when the remote clipboard
            // changes or the lock times out.
            SessionCommand::ClipboardUnlockRemoteFiles => {}
            SessionCommand::ClipboardRequestFileSize { stream_id, index } => send_clipboard(
                input,
                ClipboardMessage::SendFileContentsRequest(FileContentsRequest {
                    stream_id,
                    index: index as i32,
                    flags: FileContentsFlags::SIZE,
                    position: 0,
                    requested_size: 8,
                    data_id: None,
                }),
            ),
            SessionCommand::ClipboardRequestFileContents {
                stream_id,
                index,
                offset,
                size,
            } => send_clipboard(
                input,
                ClipboardMessage::SendFileContentsRequest(FileContentsRequest {
                    stream_id,
                    index: index as i32,
                    flags: FileContentsFlags::RANGE,
                    position: offset,
                    requested_size: size,
                    data_id: None,
                }),
            ),
            SessionCommand::Disconnect => input.request_graceful_close(),
            // Only meaningful while a reconnect countdown is running.
            SessionCommand::ReconnectNow => {}
        }
    }

    fn set_local_clipboard(&mut self, input: &RdpInputSender, local: LocalClipboard) {
        let announcement = local.announcement();
        if let Ok(mut state) = self.clipboard.lock() {
            state.local = local;
        }
        // Until the channel is ready, the backend announces the content when
        // the server asks for the format list.
        if let Some(message) = announcement {
            send_clipboard(input, message);
        }
    }

    /// Waits out the backoff delay before `attempt + 1`, counting down once a
    /// second. Returns `false` when the user ended the session meanwhile.
    async fn wait_for_retry(&mut self, attempt: u32) -> bool {
        let delay = retry_delay(attempt);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(delay.into());
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        let mut aborted = self.shared.aborted.subscribe();

        let mut seconds_left = delay;
        loop {
            self.shared
                .emit(SessionEvent::ReconnectCountdown {
                    attempt,
                    seconds_left,
                })
                .await;
            if seconds_left == 0 {
                return true;
            }
            tokio::select! {
                biased;
                _ = aborted.wait_for(|aborted| *aborted) => return false,
                command = self.commands.recv(), if self.commands_open => match command {
                    Some(SessionCommand::Disconnect) => return false,
                    None => {
                        self.commands_open = false;
                        return false;
                    }
                    Some(SessionCommand::ReconnectNow) => return true,
                    // Input and clipboard traffic is pointless while offline.
                    Some(_) => continue,
                },
                _ = ticker.tick() => {}
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            seconds_left = remaining.as_secs_f64().ceil() as u32;
        }
    }
}

fn send_input(input: &RdpInputSender, event: FastPathInputEvent) {
    if let Err(error) = input.try_send(RdpInputEvent::FastPath(smallvec![event])) {
        warn!(%error, "Dropping input");
    }
}

/// Hands a clipboard message to the CLIPRDR channel.
fn send_clipboard(input: &RdpInputSender, message: ClipboardMessage) {
    if input.send_clipboard(message).is_err() {
        debug!("Session engine stopped; dropping a clipboard message");
    }
}

/// Translates TS_POINTER_EVENT flags as produced by [`super::input`] into a
/// mouse PDU. Wheel events carry their rotation in the low bits.
fn mouse_pdu(flags: u16, x: u16, y: u16) -> MousePdu {
    let wheel = PointerFlags::VERTICAL_WHEEL | PointerFlags::HORIZONTAL_WHEEL;
    let pointer_flags = PointerFlags::from_bits_retain(flags & 0xfe00);
    let mut rotation = 0;
    if pointer_flags.intersects(wheel) {
        rotation = i16::from(flags as u8);
        if flags & PointerFlags::WHEEL_NEGATIVE.bits() != 0 {
            rotation -= 0x100;
        }
    }
    MousePdu {
        flags: pointer_flags,
        number_of_wheel_rotation_units: rotation,
        x_position: x,
        y_position: y,
    }
}

/// The H.264 decoder: FFmpeg's libavcodec, as the Flatpak runtime's codecs-extra
/// extension provides it, or else OpenH264. Without one the server falls back to
/// codecs that need no decoder.
fn h264_decoder_factory() -> Option<H264DecoderFactory> {
    // Checked once per run, so a missing decoder is reported once rather
    // than on every connection.
    static FFMPEG_AVAILABLE: OnceLock<bool> = OnceLock::new();
    let available = *FFMPEG_AVAILABLE.get_or_init(|| match ffmpeg_decoder() {
        Ok(_) => true,
        Err(error) => {
            info!(%error, "FFmpeg cannot decode H.264");
            false
        }
    });
    if available {
        info!("Using FFmpeg for H.264");
        return Some(H264DecoderFactory::new(|| match ffmpeg_decoder() {
            Ok(decoder) => Some(Box::new(decoder)),
            Err(error) => {
                warn!(%error, "Could not create the FFmpeg H.264 decoder");
                None
            }
        }));
    }
    openh264_decoder()
        .is_some()
        .then(|| H264DecoderFactory::new(openh264_decoder))
}

fn ffmpeg_decoder() -> DecoderResult<FfmpegH264Decoder> {
    // MS-RDPEVOR video is converted from RGB with BT.601 (2.2.1.6); the
    // graphics pipeline takes the planes and converts them itself.
    FfmpegH264Decoder::new(YuvMatrix::Bt601Limited)
}

/// Loads the system OpenH264 library, if there is one.
fn openh264_decoder() -> Option<Box<dyn ironrdp_egfx::decode::H264Decoder>> {
    const CANDIDATES: [&str; 3] = ["libopenh264.so.8", "libopenh264.so.7", "libopenh264.so"];
    for candidate in CANDIDATES {
        match ironrdp_egfx::decode::OpenH264Decoder::from_library_path(std::path::Path::new(
            candidate,
        )) {
            Ok(decoder) => {
                info!("Using {candidate} for H.264");
                return Some(Box::new(decoder));
            }
            Err(error) => debug!(%error, "Could not load {candidate}"),
        }
    }
    info!("OpenH264 is not available; H.264 is disabled");
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[test]
    fn retry_delay_backs_off_and_then_repeats() {
        let delays: Vec<u32> = (0..8).map(retry_delay).collect();
        assert_eq!(delays, [2, 5, 10, 20, 30, 60, 60, 60]);
    }

    fn error_of_kind(kind: ErrorKind) -> ConnectionError {
        ConnectionError {
            kind,
            message: String::new(),
        }
    }

    #[test]
    fn credential_errors_end_the_reconnect_cycle() {
        assert!(!error_of_kind(ErrorKind::Credentials).is_recoverable());
        assert!(!error_of_kind(ErrorKind::AccessDenied).is_recoverable());
        assert!(!error_of_kind(ErrorKind::CertificateRejected).is_recoverable());
        assert!(!error_of_kind(ErrorKind::Authentication).is_recoverable());
        assert!(error_of_kind(ErrorKind::Other).is_recoverable());
    }

    #[test]
    fn credssp_errors_are_classified() {
        use sspi::credssp::NStatusCode;

        let rejected = |status| {
            credssp_error_kind(&sspi::Error::new_with_nstatus(
                sspi::ErrorKind::InvalidToken,
                "CredSSP server returned an error status",
                status,
            ))
        };
        assert_eq!(rejected(NStatusCode::LOGON_FAILURE), ErrorKind::Credentials);
        assert_eq!(
            rejected(NStatusCode::ACCOUNT_LOCKED_OUT),
            ErrorKind::AccessDenied
        );
        assert_eq!(rejected(NStatusCode::NO_LOGON_SERVERS), ErrorKind::Other);

        let failed = |kind| credssp_error_kind(&sspi::Error::new(kind, "test"));
        assert_eq!(failed(sspi::ErrorKind::LogonDenied), ErrorKind::Credentials);
        assert_eq!(
            failed(sspi::ErrorKind::NoAuthenticatingAuthority),
            ErrorKind::Other
        );
        assert_eq!(failed(sspi::ErrorKind::InternalError), ErrorKind::Other);
        assert_eq!(
            failed(sspi::ErrorKind::KdcInvalidRequest),
            ErrorKind::Authentication
        );
    }

    #[test]
    fn mouse_flags_are_translated() {
        use super::super::input;

        let pdu = mouse_pdu(input::PTR_FLAGS_MOVE, 10, 20);
        assert_eq!(pdu.flags, PointerFlags::MOVE);
        assert_eq!(pdu.number_of_wheel_rotation_units, 0);
        assert_eq!((pdu.x_position, pdu.y_position), (10, 20));

        let pdu = mouse_pdu(input::PTR_FLAGS_BUTTON1 | input::PTR_FLAGS_DOWN, 0, 0);
        assert_eq!(pdu.flags, PointerFlags::LEFT_BUTTON | PointerFlags::DOWN);
    }

    #[test]
    fn wheel_rotation_keeps_its_sign() {
        let [down] = input::scroll_flags(0.0, 1.0, gtk::gdk::ScrollUnit::Wheel)[..] else {
            panic!("expected one wheel event");
        };
        let pdu = mouse_pdu(down, 0, 0);
        assert_eq!(pdu.flags, PointerFlags::VERTICAL_WHEEL);
        assert_eq!(pdu.number_of_wheel_rotation_units, -120);

        let [right] = input::scroll_flags(1.0, 0.0, gtk::gdk::ScrollUnit::Wheel)[..] else {
            panic!("expected one wheel event");
        };
        let pdu = mouse_pdu(right, 0, 0);
        assert_eq!(pdu.flags, PointerFlags::HORIZONTAL_WHEEL);
        assert_eq!(pdu.number_of_wheel_rotation_units, 120);
    }

    use super::super::input;

    /// rustls panics when it cannot pick a crypto provider, which happens as
    /// soon as dependencies enable more than one.
    #[test]
    fn tls_upgrade_selects_a_crypto_provider() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                // Accept and hang up without speaking TLS.
                drop(listener.accept().await);
            });
            let stream = TcpStream::connect(address).await.unwrap();
            assert!(ironrdp_tls::upgrade(stream, "localhost").await.is_err());
            server.await.unwrap();
        });
    }
}
