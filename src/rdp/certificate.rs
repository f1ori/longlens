/* rdp/certificate.rs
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

//! Trust-on-first-use store for RDP server certificates.
//!
//! RDP servers almost always present self-signed certificates, so instead of
//! validating a chain we remember the certificate the user accepted for each
//! `host:port` and ask again when it changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;
use x509_cert::Certificate;
use x509_cert::der::pem::LineEnding;
use x509_cert::der::{DecodePem, Encode, EncodePem};
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::time::Time;

use super::session::CertificateDetails;

/// The parts of a certificate that are compared and shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateInfo {
    pub fingerprint: String,
    pub subject: String,
    pub issuer: String,
    /// Start of the validity period in Unix time.
    pub not_before: i64,
    /// End of the validity period in Unix time.
    pub not_after: i64,
}

impl From<&Certificate> for CertificateInfo {
    fn from(certificate: &Certificate) -> Self {
        let tbs = certificate.tbs_certificate();
        Self {
            fingerprint: fingerprint(certificate),
            subject: tbs.subject().to_string(),
            issuer: tbs.issuer().to_string(),
            not_before: unix_time(tbs.validity().not_before),
            not_after: unix_time(tbs.validity().not_after),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct KnownCertificate {
    /// The certificate in PEM encoding.
    certificate: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct KnownHostsFile {
    hosts: BTreeMap<String, KnownCertificate>,
}

pub(super) struct KnownHosts {
    path: PathBuf,
}

impl KnownHosts {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn load(&self) -> KnownHostsFile {
        match std::fs::read(&self.path) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|error| {
                warn!("Could not parse {}: {error}", self.path.display());
                KnownHostsFile::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => KnownHostsFile::default(),
            Err(error) => {
                warn!("Could not read {}: {error}", self.path.display());
                KnownHostsFile::default()
            }
        }
    }

    pub fn get(&self, host: &str, port: u16) -> Option<CertificateInfo> {
        let known = self.load().hosts.remove(&key(host, port))?;
        Certificate::from_pem(known.certificate)
            .inspect_err(|error| warn!("Could not parse the certificate of {host}: {error}"))
            .ok()
            .map(|certificate| (&certificate).into())
    }

    pub fn remember(&self, host: &str, port: u16, certificate: &Certificate) {
        let certificate = match certificate.to_pem(LineEnding::LF) {
            Ok(certificate) => certificate,
            Err(error) => {
                warn!("Could not encode the certificate of {host}: {error}");
                return;
            }
        };
        let mut file = self.load();
        file.hosts
            .insert(key(host, port), KnownCertificate { certificate });
        if let Err(error) = write(&self.path, &file) {
            warn!(
                "Could not store server certificate in {}: {error}",
                self.path.display()
            );
        }
    }
}

fn write(path: &Path, file: &KnownHostsFile) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(file).map_err(std::io::Error::other)?;
    gtk::glib::file_set_contents(path, &data).map_err(std::io::Error::other)
}

fn key(host: &str, port: u16) -> String {
    format!("{}:{port}", host.to_ascii_lowercase())
}

/// Colon separated upper-case SHA-256 fingerprint of the DER encoding.
pub(super) fn fingerprint(certificate: &Certificate) -> String {
    let der = certificate.to_der().unwrap_or_default();
    Sha256::digest(&der)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn unix_time(time: Time) -> i64 {
    // X.509 dates end in the year 9999, far below the limit.
    time.to_unix_duration().as_secs() as i64
}

pub(super) fn details(
    host: &str,
    port: u16,
    certificate: &Certificate,
    previous: Option<CertificateInfo>,
) -> CertificateDetails {
    let names = certificate_names(certificate);
    CertificateDetails {
        host: host.to_owned(),
        port,
        host_mismatch: !names.iter().any(|name| name_matches(name, host)),
        current: certificate.into(),
        previous,
    }
}

fn common_name(certificate: &Certificate) -> Option<String> {
    const COMMON_NAME: x509_cert::der::asn1::ObjectIdentifier =
        x509_cert::der::asn1::ObjectIdentifier::new_unwrap("2.5.4.3");
    certificate
        .tbs_certificate()
        .subject()
        .iter()
        .find(|attribute| attribute.oid == COMMON_NAME)
        .map(|attribute| {
            // The attribute value is a DirectoryString; its Display impl via
            // the RDN gives "CN=...", so strip the prefix instead of decoding
            // every string variant by hand.
            let text = attribute.to_string();
            text.strip_prefix("CN=").unwrap_or(&text).to_owned()
        })
}

/// DNS names and IP addresses the certificate is valid for.
fn certificate_names(certificate: &Certificate) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(Some(san)) = certificate
        .tbs_certificate()
        .get_extension::<SubjectAltName>()
    {
        for name in san.1.0 {
            match name {
                GeneralName::DnsName(dns) => names.push(dns.as_str().to_owned()),
                GeneralName::IpAddress(ip) => {
                    let bytes = ip.as_bytes();
                    if let Ok(v4) = <[u8; 4]>::try_from(bytes) {
                        names.push(std::net::Ipv4Addr::from(v4).to_string());
                    } else if let Ok(v6) = <[u8; 16]>::try_from(bytes) {
                        names.push(std::net::Ipv6Addr::from(v6).to_string());
                    }
                }
                _ => {}
            }
        }
    }
    names.extend(common_name(certificate));
    names
}

fn name_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return host
            .split_once('.')
            .is_some_and(|(label, rest)| !label.is_empty() && rest == suffix);
    }
    if pattern == host {
        return true;
    }
    // Windows names its certificate after the bare computer name, which the
    // user often reaches with a fully qualified name.
    host.split_once('.')
        .is_some_and(|(label, _)| !pattern.contains('.') && label == pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An arbitrary public root certificate.
    const CERTIFICATE: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBtjCCAVugAwIBAgITBmyf1XSXNmY/Owua2eiedgPySjAKBggqhkjOPQQDAjA5\n\
MQswCQYDVQQGEwJVUzEPMA0GA1UEChMGQW1hem9uMRkwFwYDVQQDExBBbWF6b24g\n\
Um9vdCBDQSAzMB4XDTE1MDUyNjAwMDAwMFoXDTQwMDUyNjAwMDAwMFowOTELMAkG\n\
A1UEBhMCVVMxDzANBgNVBAoTBkFtYXpvbjEZMBcGA1UEAxMQQW1hem9uIFJvb3Qg\n\
Q0EgMzBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABCmXp8ZBf8ANm+gBG1bG8lKl\n\
ui2yEujSLtf6ycXYqm0fc4E7O5hrOXwzpcVOho6AF2hiRVd9RFgdszflZwjrZt6j\n\
QjBAMA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgGGMB0GA1UdDgQWBBSr\n\
ttvXBp43rDCGB5Fwx5zEGbF4wDAKBggqhkjOPQQDAgNJADBGAiEA4IWSoxe3jfkr\n\
BqWTrBqYaGFy+uGh0PsceGCmQ5nFuMQCIQCcAu/xlJyzlvnrxir4tiz+OpAUFteM\n\
YyRIHN8wfdVoOw==\n\
-----END CERTIFICATE-----\n";

    #[test]
    fn names_match_exactly_and_by_wildcard() {
        assert!(name_matches("server.example.com", "SERVER.example.com"));
        assert!(name_matches("*.example.com", "server.example.com"));
        assert!(!name_matches("*.example.com", "example.com"));
        assert!(!name_matches("other.example.com", "server.example.com"));
    }

    #[test]
    fn computer_name_matches_fqdn() {
        assert!(name_matches("WIN-SERVER", "win-server.corp.example"));
        assert!(!name_matches("WIN-SERVER", "other.corp.example"));
    }

    #[test]
    fn known_hosts_round_trip() {
        let path = std::env::temp_dir().join(format!(
            "longlens-known-hosts-{}.json",
            uuid::Uuid::new_v4()
        ));
        let hosts = KnownHosts::new(path.clone());
        assert_eq!(hosts.get("host", 3389), None);
        let certificate = Certificate::from_pem(CERTIFICATE).unwrap();
        hosts.remember("Host", 3389, &certificate);
        assert_eq!(hosts.get("host", 3389), Some((&certificate).into()));
        assert_eq!(hosts.get("host", 3390), None);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn file_of_older_versions_counts_as_empty() {
        let path = std::env::temp_dir().join(format!(
            "longlens-known-hosts-{}.json",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &path,
            r#"{"hosts":{"host:3389":{"fingerprint":"AA","subject":"CN=a","issuer":"CN=b"}}}"#,
        )
        .unwrap();
        let hosts = KnownHosts::new(path.clone());
        assert_eq!(hosts.get("host", 3389), None);
        std::fs::remove_file(path).ok();
    }
}
