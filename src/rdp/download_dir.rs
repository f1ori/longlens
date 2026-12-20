/* rdp/download_dir.rs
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

//! Directories holding files downloaded from the remote clipboard.
//!
//! Nothing tells when the application pasting the files has finished copying
//! them, so they are removed some time after the clipboard stops offering them,
//! or when the application exits.

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk::glib;
use tracing::{info, warn};

/// How long files stay around for a paste that is still copying them.
const GRACE_PERIOD: Duration = Duration::from_secs(60 * 60);

/// A download in progress, removed on drop unless it is kept.
#[derive(Debug)]
pub(super) struct DownloadDir(Option<PathBuf>);

impl DownloadDir {
    pub(super) fn create() -> io::Result<Self> {
        Self::create_in(&root())
    }

    fn create_in(root: &Path) -> io::Result<Self> {
        let path = root.join(uuid::Uuid::new_v4().to_string());
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
        Ok(Self(Some(path)))
    }

    pub(super) fn path(&self) -> &Path {
        self.0.as_deref().expect("only keep() takes the path")
    }

    /// Hands the files over to the pasting application.
    pub(super) fn keep(mut self) -> KeptDownload {
        KeptDownload(self.0.take().expect("only keep() takes the path"))
    }
}

impl Drop for DownloadDir {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            remove(&path);
        }
    }
}

/// A finished download, removed a grace period after it is dropped.
#[derive(Debug)]
pub struct KeptDownload(PathBuf);

impl Drop for KeptDownload {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.0);
        glib::timeout_add_once(GRACE_PERIOD, move || remove(&path));
    }
}

/// Removes all downloads, finished or not. Pastes do not outlive the
/// application, and after a crash the next start cleans up.
pub fn remove_all_downloads() {
    remove(&root());
}

fn root() -> PathBuf {
    glib::user_cache_dir().join("longlens").join("clipboard")
}

fn remove(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Ok(()) => info!(path = %path.display(), "Removed downloaded clipboard files"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => warn!(
            "Could not remove downloaded clipboard files in {}: {error}",
            path.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn test_root() -> PathBuf {
        std::env::temp_dir().join(format!("longlens-test-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn unfinished_downloads_are_removed_at_once() {
        let root = test_root();
        let dir = DownloadDir::create_in(&root).unwrap();
        let path = dir.path().to_owned();
        std::fs::write(path.join("file"), "data").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);

        drop(dir);
        assert!(!path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn kept_downloads_outlive_the_clipboard_offer() {
        let root = test_root();
        let dir = DownloadDir::create_in(&root).unwrap();
        let path = dir.path().to_owned();

        drop(dir.keep());
        assert!(path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
