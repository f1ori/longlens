/* rdp/cliprdr.rs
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

//! IronRDP clipboard backend that bridges CLIPRDR to [`SessionEvent`]s.
//!
//! The backend runs on the session worker. Remote clipboard activity is
//! forwarded to the GTK side as events; requests from the server for local
//! clipboard contents are answered from [`LocalClipboard`], which the worker
//! keeps up to date with what the widget announced.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use ironrdp_client::rdp::RdpInputSender;
use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFileAttributes, ClipboardFormat, ClipboardFormatId, ClipboardFormatName,
    ClipboardGeneralCapabilityFlags, FileContentsFlags, FileContentsRequest, FileContentsResponse,
    FileDescriptor, FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use tracing::{info, warn};

use super::clipboard_codec::sanitize_remote_file_name;
use super::session::{LocalClipboardFile, RemoteClipboardFile, SessionEvent};

/// What the local side currently offers to the server.
#[derive(Debug, Default)]
pub(super) enum LocalClipboard {
    #[default]
    Empty,
    Text(String),
    Files(Vec<LocalClipboardFile>),
}

impl LocalClipboard {
    /// The message that announces this content to the server, if any.
    pub fn announcement(&self) -> Option<ClipboardMessage> {
        match self {
            Self::Empty => None,
            Self::Text(_) => Some(ClipboardMessage::SendInitiateCopy(vec![
                ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
            ])),
            Self::Files(files) => Some(ClipboardMessage::SendInitiateFileCopy(
                files.iter().map(file_descriptor).collect(),
            )),
        }
    }
}

fn file_descriptor(file: &LocalClipboardFile) -> FileDescriptor {
    let attributes = if file.is_directory {
        ClipboardFileAttributes::DIRECTORY
    } else {
        ClipboardFileAttributes::NORMAL
    };
    FileDescriptor::new(file.name.clone())
        .with_attributes(attributes)
        .with_file_size(file.size)
}

/// State shared between the backend, which lives inside the CLIPRDR channel,
/// and the session worker.
#[derive(Debug, Default)]
pub(super) struct ClipboardState {
    pub local: LocalClipboard,
    /// Format ID the server uses for its file list, when it offers files.
    pub remote_file_list_format: Option<ClipboardFormatId>,
}

#[derive(Debug)]
pub(super) struct Backend {
    state: Arc<Mutex<ClipboardState>>,
    output: async_channel::Sender<SessionEvent>,
    /// Replies the backend cannot hand back synchronously go through the
    /// session loop.
    messages: RdpInputSender,
}

ironrdp_core::impl_as_any!(Backend);

impl Backend {
    pub fn new(
        state: Arc<Mutex<ClipboardState>>,
        output: async_channel::Sender<SessionEvent>,
        messages: RdpInputSender,
    ) -> Self {
        Self {
            state,
            output,
            messages,
        }
    }

    fn emit(&self, event: SessionEvent) {
        let _ = self.output.send_blocking(event);
    }

    fn reply(&self, message: ClipboardMessage) {
        let _ = self.messages.send_clipboard(message);
    }

    fn local_file(&self, index: i32) -> Option<LocalClipboardFile> {
        let state = self.state.lock().ok()?;
        match &state.local {
            LocalClipboard::Files(files) => usize::try_from(index)
                .ok()
                .and_then(|index| files.get(index))
                .cloned(),
            _ => None,
        }
    }
}

/// Builds a [`Backend`] for every connection the session engine makes.
pub(super) struct BackendFactory {
    pub state: Arc<Mutex<ClipboardState>>,
    pub output: async_channel::Sender<SessionEvent>,
    pub messages: RdpInputSender,
}

impl CliprdrBackendFactory for BackendFactory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend::new(
            self.state.clone(),
            self.output.clone(),
            self.messages.clone(),
        ))
    }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        ".cliprdr"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
            | ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA
    }

    fn on_ready(&mut self) {
        info!("Clipboard channel ready");
    }

    fn on_request_format_list(&mut self) {
        // The channel is initialised; announce what we already have.
        let announcement = self
            .state
            .lock()
            .ok()
            .and_then(|state| state.local.announcement());
        self.reply(announcement.unwrap_or(ClipboardMessage::SendInitiateCopy(Vec::new())));
    }

    fn on_process_negotiated_capabilities(
        &mut self,
        capabilities: ClipboardGeneralCapabilityFlags,
    ) {
        info!(?capabilities, "Negotiated clipboard capabilities");
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let file_list = available_formats.iter().find(|format| {
            format
                .name()
                .is_some_and(|name| name.value() == ClipboardFormatName::FILE_LIST.value())
        });
        if let Ok(mut state) = self.state.lock() {
            state.remote_file_list_format = file_list.map(ClipboardFormat::id);
        }
        if file_list.is_some() {
            info!("Remote clipboard offered files");
            self.emit(SessionEvent::ClipboardRemoteFilesAvailable);
        } else if available_formats.iter().any(|format| {
            format.id() == ClipboardFormatId::CF_UNICODETEXT
                || format.id() == ClipboardFormatId::CF_TEXT
        }) {
            info!("Remote clipboard offered text");
            self.emit(SessionEvent::ClipboardRemoteTextAvailable);
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let text = match self.state.lock().ok().map(|state| match &state.local {
            LocalClipboard::Text(text) => Some(text.clone()),
            _ => None,
        }) {
            Some(Some(text)) if request.format == ClipboardFormatId::CF_UNICODETEXT => text,
            _ => {
                warn!(format = ?request.format, "Server requested an unavailable clipboard format");
                self.reply(ClipboardMessage::SendFormatData(
                    OwnedFormatDataResponse::new_error(),
                ));
                return;
            }
        };
        self.reply(ClipboardMessage::SendFormatData(
            OwnedFormatDataResponse::new_unicode_string(&text),
        ));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() {
            warn!("Remote clipboard data request failed");
            return;
        }
        match response.to_unicode_string() {
            Ok(text) => {
                info!(
                    chars = text.chars().count(),
                    "Received remote clipboard text"
                );
                self.emit(SessionEvent::ClipboardText(text));
            }
            Err(error) => warn!(%error, "Could not decode remote clipboard text"),
        }
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        let stream_id = request.stream_id;
        let response = match self.local_file(request.index) {
            Some(file) if request.flags.contains(FileContentsFlags::SIZE) => {
                FileContentsResponse::new_size_response(stream_id, file.size)
            }
            Some(file) if request.flags.contains(FileContentsFlags::RANGE) => {
                match read_range(&file, request.position, request.requested_size) {
                    Ok(data) => FileContentsResponse::new_data_response(stream_id, data),
                    Err(error) => {
                        warn!(path = %file.path.display(), %error, "Could not read clipboard file");
                        FileContentsResponse::new_error(stream_id)
                    }
                }
            }
            _ => FileContentsResponse::new_error(stream_id),
        };
        self.reply(ClipboardMessage::SendFileContentsResponse(response));
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let data = if response.is_error() {
            Vec::new()
        } else {
            response.data().to_vec()
        };
        self.emit(SessionEvent::ClipboardRemoteFileContents {
            stream_id: response.stream_id(),
            data,
        });
    }

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], _clip_data_id: Option<u32>) {
        let files: Vec<RemoteClipboardFile> = files
            .iter()
            .filter_map(|file| {
                Some(RemoteClipboardFile {
                    name: sanitize_remote_file_name(&file.name)?,
                    size: file.file_size.unwrap_or(0),
                    is_directory: file.attributes.is_some_and(|attributes| {
                        attributes.contains(ClipboardFileAttributes::DIRECTORY)
                    }),
                })
            })
            .collect();
        info!(
            count = files.len(),
            ?files,
            "Received remote clipboard file list"
        );
        self.emit(SessionEvent::ClipboardRemoteFiles(files));
    }
}

fn read_range(file: &LocalClipboardFile, offset: u64, size: u32) -> std::io::Result<Vec<u8>> {
    let mut handle = File::open(&file.path)?;
    handle.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::with_capacity(size as usize);
    handle.take(u64::from(size)).read_to_end(&mut data)?;
    Ok(data)
}
