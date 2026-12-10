/* rdp/transfer.rs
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

//! Progress tracking for files copied from the remote clipboard.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::glib::prelude::*;
use gtk::subclass::prelude::ObjectSubclassIsExt;

use super::RdpWidget;

/// Transfers finishing faster than this are never shown.
const SHOW_DELAY: Duration = Duration::from_millis(500);
/// Minimum time between two progress notifications of a transfer.
const UPDATE_INTERVAL: Duration = Duration::from_millis(100);

/// Combined progress of all running transfers worth showing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferProgress {
    pub files: u32,
    pub received: u64,
    pub total: u64,
}

impl TransferProgress {
    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.received as f64 / self.total as f64).min(1.0)
    }
}

struct Transfer {
    files: u32,
    total: u64,
    received: Cell<u64>,
    cancelled: Cell<bool>,
    started: Instant,
    last_update: Cell<Instant>,
}

/// The transfers currently running for one RDP widget.
#[derive(Default)]
pub(in crate::rdp) struct Transfers(RefCell<Vec<Rc<Transfer>>>);

impl Transfers {
    pub(in crate::rdp) fn cancel_all(&self) {
        for transfer in self.0.borrow().iter() {
            transfer.cancelled.set(true);
        }
    }

    pub(in crate::rdp) fn progress(&self) -> Option<TransferProgress> {
        self.0
            .borrow()
            .iter()
            .filter(|transfer| {
                !transfer.cancelled.get() && transfer.started.elapsed() >= SHOW_DELAY
            })
            .fold(None, |progress, transfer| {
                let progress = progress.unwrap_or_default();
                Some(TransferProgress {
                    files: progress.files + transfer.files,
                    received: progress.received + transfer.received.get(),
                    total: progress.total + transfer.total,
                })
            })
    }
}

/// Keeps a transfer registered with its widget until dropped, which also
/// covers the pasting application giving up halfway.
pub(in crate::rdp) struct TransferGuard {
    widget: glib::WeakRef<RdpWidget>,
    transfer: Rc<Transfer>,
}

impl TransferGuard {
    pub(in crate::rdp) fn new(widget: &RdpWidget, files: u32, total: u64) -> Self {
        let now = Instant::now();
        let transfer = Rc::new(Transfer {
            files,
            total,
            received: Cell::new(0),
            cancelled: Cell::new(false),
            started: now,
            last_update: Cell::new(now),
        });
        let transfers = &widget.imp().clipboard.transfers;
        transfers.0.borrow_mut().push(transfer.clone());

        // Show up in time even if the server is slow to send the first chunk.
        let widget = widget.downgrade();
        let notify_widget = widget.clone();
        glib::timeout_add_local_once(SHOW_DELAY, move || notify(&notify_widget));
        Self { widget, transfer }
    }

    pub(in crate::rdp) fn cancelled(&self) -> bool {
        self.transfer.cancelled.get()
    }

    pub(in crate::rdp) fn set_received(&self, received: u64) {
        self.transfer.received.set(received);
        if self.transfer.last_update.get().elapsed() >= UPDATE_INTERVAL {
            self.transfer.last_update.set(Instant::now());
            notify(&self.widget);
        }
    }
}

impl Drop for TransferGuard {
    fn drop(&mut self) {
        if let Some(widget) = self.widget.upgrade() {
            let transfers = &widget.imp().clipboard.transfers;
            transfers
                .0
                .borrow_mut()
                .retain(|transfer| !Rc::ptr_eq(transfer, &self.transfer));
        }
        notify(&self.widget);
    }
}

fn notify(widget: &glib::WeakRef<RdpWidget>) {
    if let Some(widget) = widget.upgrade() {
        widget.emit_by_name::<()>("transfer-progress-changed", &[]);
    }
}
