/* rdp_file.rs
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

//! Parsing of Windows `.rdp` files.

use std::path::Path;

use tracing::warn;

pub struct RdpConnection {
    pub name: String,
    pub hostname: String,
    pub username: String,
}

pub fn parse_file(path: &Path) -> Option<RdpConnection> {
    let contents = match std::fs::read(path) {
        Ok(contents) => contents,
        Err(error) => {
            warn!("Could not read .rdp file {}: {error}", path.display());
            return None;
        }
    };
    let parsed = ironrdp_rdpfile::parse(&decode(&contents));
    if !parsed.errors.is_empty() {
        warn!(
            "Ignoring {} malformed lines in {}",
            parsed.errors.len(),
            path.display()
        );
    }
    let properties = parsed.properties;
    let text = |key: &str| -> String {
        properties
            .get::<&str>(key)
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    };

    let hostname = text("full address");
    if hostname.is_empty() {
        warn!("No address in .rdp file {}", path.display());
        return None;
    }
    let user = text("username");
    let domain = text("domain");
    let port = properties
        .get::<i64>("server port")
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(0);

    let hostname = if port != 0 && port != 3389 && !hostname.contains(':') {
        format!("{hostname}:{port}")
    } else {
        hostname
    };
    let username = if domain.is_empty() {
        user
    } else {
        format!("{domain}\\{user}")
    };
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| hostname.clone());

    Some(RdpConnection {
        name,
        hostname,
        username,
    })
}

/// `.rdp` files written by Windows are UTF-16 with a byte order mark.
fn decode(contents: &[u8]) -> String {
    let utf16 = |bytes: &[u8], from: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| from([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    };
    match contents {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(contents).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn parse_str(file_name: &str, contents: &str) -> Option<RdpConnection> {
        let path = std::env::temp_dir().join(file_name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        let connection = parse_file(&path);
        std::fs::remove_file(path).ok();
        connection
    }

    #[test]
    fn parses_address_port_and_domain() {
        let connection = parse_str(
            "longlens-test-full.rdp",
            "full address:s:server.example.com\nserver port:i:3390\nusername:s:alice\ndomain:s:CORP\n",
        )
        .unwrap();
        assert_eq!(connection.name, "longlens-test-full");
        assert_eq!(connection.hostname, "server.example.com:3390");
        assert_eq!(connection.username, "CORP\\alice");
    }

    #[test]
    fn default_port_is_not_appended() {
        let connection = parse_str(
            "longlens-test-default.rdp",
            "full address:s:host\nserver port:i:3389\nusername:s:bob\n",
        )
        .unwrap();
        assert_eq!(connection.hostname, "host");
        assert_eq!(connection.username, "bob");
    }

    #[test]
    fn port_in_address_is_preserved() {
        let connection = parse_str(
            "longlens-test-inline.rdp",
            "full address:s:host:4000\nserver port:i:3390\n",
        )
        .unwrap();
        assert_eq!(connection.hostname, "host:4000");
    }

    #[test]
    fn utf16_files_are_decoded() {
        let mut contents = vec![0xff, 0xfe];
        for unit in "full address:s:host\r\nusername:s:dave\r\n".encode_utf16() {
            contents.extend_from_slice(&unit.to_le_bytes());
        }
        let path = std::env::temp_dir().join("longlens-test-utf16.rdp");
        std::fs::write(&path, contents).unwrap();
        let connection = parse_file(&path);
        std::fs::remove_file(path).ok();
        let connection = connection.unwrap();
        assert_eq!(connection.hostname, "host");
        assert_eq!(connection.username, "dave");
    }

    #[test]
    fn missing_address_returns_none() {
        assert!(parse_str("longlens-test-empty.rdp", "username:s:carol\n").is_none());
    }
}
