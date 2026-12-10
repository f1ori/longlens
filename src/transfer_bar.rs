/* transfer_bar.rs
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

//! Overlay showing the progress of files copied from the remote.

use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use gtk::glib::subclass::Signal;

use crate::rdp::TransferProgress;

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/de/f1ori/longlens/ui/transfer_bar.ui")]
    pub struct LlTransferBar {
        #[template_child]
        pub revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub title: TemplateChild<gtk::Label>,
        #[template_child]
        pub progressbar: TemplateChild<gtk::ProgressBar>,
        #[template_child]
        pub size_label: TemplateChild<gtk::Label>,
    }

    #[gtk::template_callbacks]
    impl LlTransferBar {
        #[template_callback]
        fn handle_cancel_clicked(&self, _button: &gtk::Button) {
            self.obj().emit_by_name::<()>("cancelled", &[]);
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LlTransferBar {
        const NAME: &'static str = "LlTransferBar";
        type Type = super::LlTransferBar;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for LlTransferBar {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| vec![Signal::builder("cancelled").build()])
        }
    }

    impl WidgetImpl for LlTransferBar {}

    impl BinImpl for LlTransferBar {}
}

glib::wrapper! {
    pub struct LlTransferBar(ObjectSubclass<imp::LlTransferBar>)
        @extends gtk::Widget, adw::Bin,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LlTransferBar {
    /// Shows the given progress, or hides the bar when nothing is running.
    pub fn set_progress(&self, progress: Option<TransferProgress>) {
        let imp = self.imp();
        imp.revealer.set_reveal_child(progress.is_some());
        let Some(progress) = progress else {
            return;
        };

        let title = ngettext(
            "Copying %d file from the remote to this computer…",
            "Copying %d files from the remote to this computer…",
            progress.files,
        )
        .replace("%d", &progress.files.to_string());
        imp.title.set_label(&title);
        imp.progressbar.set_fraction(progress.fraction());
        // Translators: Progress of a file transfer, e.g. “12.3 MB of 1.2 GB”
        let size = gettext("%1$s of %2$s")
            .replace("%1$s", &glib::format_size(progress.received))
            .replace("%2$s", &glib::format_size(progress.total));
        imp.size_label.set_label(&size);
    }
}
