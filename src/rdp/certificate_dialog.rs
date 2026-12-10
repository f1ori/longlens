/* rdp/certificate_dialog.rs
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

//! Asks whether to trust a server certificate, comparing it with the one
//! trusted before if it changed.

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;

use super::certificate::CertificateInfo;
use super::session::CertificateDetails;

/// Width of the table that fits two fingerprints side by side.
const WIDE_TABLE_WIDTH: i32 = 540;
/// Width of the parent's surface, shadows included, from which on the dialog
/// has room for the wide table.
const WIDE_PARENT_WIDTH: i32 = 720;

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(resource = "/de/f1ori/longlens/ui/certificate_dialog.ui")]
    pub struct CertificateDialog {
        #[template_child]
        pub mismatch_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub table: TemplateChild<gtk::Grid>,
        #[template_child]
        pub previous_heading: TemplateChild<gtk::Label>,
        #[template_child]
        pub previous_subject: TemplateChild<gtk::Label>,
        #[template_child]
        pub previous_issuer: TemplateChild<gtk::Label>,
        #[template_child]
        pub previous_not_before: TemplateChild<gtk::Label>,
        #[template_child]
        pub previous_not_after: TemplateChild<gtk::Label>,
        #[template_child]
        pub previous_fingerprint: TemplateChild<gtk::Label>,
        #[template_child]
        pub current_heading: TemplateChild<gtk::Label>,
        #[template_child]
        pub current_subject: TemplateChild<gtk::Label>,
        #[template_child]
        pub current_issuer: TemplateChild<gtk::Label>,
        #[template_child]
        pub current_not_before: TemplateChild<gtk::Label>,
        #[template_child]
        pub current_not_after: TemplateChild<gtk::Label>,
        #[template_child]
        pub current_fingerprint: TemplateChild<gtk::Label>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CertificateDialog {
        const NAME: &'static str = "LongLensCertificateDialog";
        type Type = super::CertificateDialog;
        type ParentType = adw::AlertDialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for CertificateDialog {}
    impl WidgetImpl for CertificateDialog {}
    impl AdwDialogImpl for CertificateDialog {}
    impl AdwAlertDialogImpl for CertificateDialog {}

    impl CertificateDialog {
        pub(super) fn show_current(&self, certificate: &CertificateInfo) {
            fill(
                certificate,
                [
                    &self.current_subject,
                    &self.current_issuer,
                    &self.current_not_before,
                    &self.current_not_after,
                    &self.current_fingerprint,
                ],
            );
        }

        /// Adds the column with the previously trusted certificate.
        pub(super) fn show_previous(&self, certificate: &CertificateInfo) {
            let labels: [&gtk::Label; 5] = [
                &self.previous_subject,
                &self.previous_issuer,
                &self.previous_not_before,
                &self.previous_not_after,
                &self.previous_fingerprint,
            ];
            fill(certificate, labels);
            for label in labels {
                label.set_visible(true);
            }
            self.previous_heading.set_visible(true);
            self.current_heading.set_visible(true);
        }
    }

    fn fill(
        certificate: &CertificateInfo,
        [subject, issuer, not_before, not_after, fingerprint]: [&gtk::Label; 5],
    ) {
        subject.set_label(&certificate.subject);
        issuer.set_label(&certificate.issuer);
        not_before.set_label(&format_date(certificate.not_before));
        not_after.set_label(&format_date(certificate.not_after));
        fingerprint.set_label(&split_fingerprint(&certificate.fingerprint));
    }
}

glib::wrapper! {
    pub struct CertificateDialog(ObjectSubclass<imp::CertificateDialog>)
        @extends adw::AlertDialog, adw::Dialog, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl CertificateDialog {
    pub fn new(details: &CertificateDetails, parent: Option<&gtk::Window>) -> Self {
        let dialog: Self = glib::Object::builder().build();
        let imp = dialog.imp();
        let (heading, body) = if details.previous.is_some() {
            (
                gettext("The server certificate has changed"),
                gettext(
                    "“{}” presented a different certificate than the one you trusted before. The server may have renewed it, or someone may be intercepting the connection.",
                ),
            )
        } else {
            (
                gettext("Untrusted server certificate"),
                gettext(
                    "The identity of “{}” could not be verified. Only continue if you recognize this certificate.",
                ),
            )
        };
        dialog.set_heading(Some(&heading));
        dialog.set_body(&body.replace("{}", &format!("{}:{}", details.host, details.port)));
        imp.mismatch_label.set_visible(details.host_mismatch);
        imp.show_current(&details.current);
        if let Some(previous) = &details.previous {
            imp.show_previous(previous);
            // Alert dialogs only grow beyond their default width if their
            // content cannot shrink.
            if let Some(surface) = parent.and_then(|parent| parent.surface()) {
                surface
                    .bind_property("width", &*imp.table, "width-request")
                    .transform_to(|_, width: i32| {
                        Some(if width >= WIDE_PARENT_WIDTH {
                            WIDE_TABLE_WIDTH
                        } else {
                            -1
                        })
                    })
                    .sync_create()
                    .build();
            }
        }
        dialog
    }
}

fn format_date(unix_time: i64) -> String {
    glib::DateTime::from_unix_local(unix_time)
        // Translators: date format of a certificate's validity, see
        // https://docs.gtk.org/glib/method.DateTime.format.html
        .and_then(|date| date.format(&gettext("%B %-e, %Y")))
        .map(Into::into)
        .unwrap_or_default()
}

/// Breaks a fingerprint into lines of eight bytes, so that two of them are
/// easy to compare side by side. A zero-width space lets narrow windows wrap
/// each line in the middle.
fn split_fingerprint(fingerprint: &str) -> String {
    let bytes: Vec<_> = fingerprint.split(':').collect();
    let lines: Vec<_> = bytes
        .chunks(8)
        .map(|line| {
            let halves: Vec<_> = line.chunks(4).map(|half| half.join(":")).collect();
            halves.join(":\u{200B}")
        })
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_split_into_lines_of_eight_bytes() {
        assert_eq!(
            split_fingerprint("00:01:02:03:04:05:06:07:08:09"),
            "00:01:02:03:\u{200B}04:05:06:07\n08:09"
        );
    }
}
