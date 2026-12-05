/* rdp/clipboard_codec.rs
 *
 * Copyright 2026 Florian Richter
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Helpers for RDP clipboard payloads.

pub(super) fn sanitize_remote_file_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    let path = std::path::Path::new(&name);
    let file_name = path.file_name()?.to_str()?.to_owned();
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        None
    } else {
        Some(file_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_file_names_are_reduced_to_the_last_component() {
        assert_eq!(
            sanitize_remote_file_name("dir\\file.txt").as_deref(),
            Some("file.txt")
        );
        assert_eq!(sanitize_remote_file_name("..").as_deref(), None);
        assert_eq!(sanitize_remote_file_name("").as_deref(), None);
    }
}
