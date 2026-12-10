/* window.rs
 *
 * Copyright 2025 Florian Richter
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

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use std::cell::OnceCell;
use std::rc::Rc;

use crate::connection_controller::ConnectionController;
use crate::destinations_page::LlDestinationPage;
use crate::fullscreen_bar::LlFullscreenBar;
use crate::model::destination_object::ConnectionOptions;
use crate::rdp::{RdpState, RdpWidget};
use crate::theme_selector::LlThemeSelector;
use crate::transfer_bar::LlTransferBar;

fn stack_page(state: RdpState, n_destinations: u32) -> &'static str {
    if state == RdpState::Connected {
        "rdppage"
    } else if state == RdpState::Interrupted {
        "reconnectpage"
    } else if state == RdpState::Connecting {
        "connectingpage"
    } else if n_destinations == 0 {
        "emptypage"
    } else {
        "destinationspage"
    }
}

/// True while a session exists, whether it is being established, live, or
/// being restored after a network drop.
fn has_session(state: RdpState) -> bool {
    state != RdpState::Disconnected
}

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(resource = "/de/f1ori/longlens/ui/window.ui")]
    pub struct LongLensWindow {
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub destinations_page: TemplateChild<LlDestinationPage>,
        #[template_child]
        pub headerbar: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub disconnectbutton: TemplateChild<gtk::Button>,
        #[template_child]
        pub adddestinationbutton: TemplateChild<adw::SplitButton>,
        #[template_child]
        pub primarymenubutton: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub fullscreenbutton: TemplateChild<gtk::Button>,
        #[template_child]
        pub fullscreen_bar: TemplateChild<LlFullscreenBar>,
        #[template_child]
        pub rdpwidget: TemplateChild<RdpWidget>,
        #[template_child]
        pub reconnect_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub reconnect_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub reconnect_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub transfer_bar: TemplateChild<LlTransferBar>,
        pub connection_controller: OnceCell<Rc<ConnectionController>>,
    }
    #[gtk::template_callbacks]
    impl LongLensWindow {
        #[template_callback]
        fn handle_disconnectbutton_clicked(&self, _button: &gtk::Button) {
            self.obj().connection_controller().disconnect();
        }

        #[template_callback]
        fn handle_adddestinationbutton_clicked(&self, _button: &gtk::Widget) {
            self.destinations_page.show_add_dialog();
        }

        #[template_callback]
        fn handle_connection_failed(&self, reason: String) {
            let dialog = adw::AlertDialog::new(Some(&gettext("Connection error")), Some(&reason));
            dialog.add_response("close", &gettext("Close"));
            dialog.present(Some(&*self.obj()));
        }

        #[template_callback]
        fn handle_fullscreenbutton_clicked(&self, _button: &gtk::Button) {
            self.obj().fullscreen();
        }

        #[template_callback]
        fn handle_reconnect_now_clicked(&self, _button: &gtk::Button) {
            self.rdpwidget.reconnect_now();
        }

        #[template_callback]
        fn handle_transfer_cancelled(&self, _bar: &LlTransferBar) {
            self.rdpwidget.cancel_transfers();
        }

        #[template_callback]
        fn handle_transfer_progress_changed(&self, _widget: &RdpWidget) {
            self.transfer_bar
                .set_progress(self.rdpwidget.transfer_progress());
        }

        /// Reflects the reconnect cycle reported by the RDP widget on the
        /// "Connection Lost" page.
        pub(super) fn update_reconnect_page(&self) {
            if self.rdpwidget.state() != RdpState::Interrupted {
                return;
            }

            let title = self
                .obj()
                .connection_controller()
                .current_display_title()
                .unwrap_or_default();
            let description = if self.rdpwidget.reconnect_restores_session() {
                // Translators: %s is the destination name, e.g. “Office PC (10.0.0.5)”
                gettext("Lost the connection to “%s”. Your session will be restored.")
            } else {
                // Translators: %s is the destination name, e.g. “Office PC (10.0.0.5)”
                gettext("Lost the connection to “%s”.")
            };
            self.reconnect_page
                .set_description(Some(&description.replace("%s", &title)));

            let seconds_left = self.rdpwidget.reconnect_seconds_left();
            self.reconnect_spinner.set_visible(seconds_left == 0);
            let status = if seconds_left == 0 {
                gettext("Reconnecting…")
            } else {
                ngettext(
                    "Retrying in %d second…",
                    "Retrying in %d seconds…",
                    seconds_left,
                )
                .replace("%d", &seconds_left.to_string())
            };
            self.reconnect_status_label.set_label(&status);
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LongLensWindow {
        const NAME: &'static str = "LongLensWindow";
        type Type = super::LongLensWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for LongLensWindow {
        fn constructed(&self) {
            self.parent_constructed();

            self.rdpwidget
                .bind_property::<gtk::Button>("state", self.disconnectbutton.as_ref(), "visible")
                .transform_to(|_binding, value: glib::Value| {
                    let state = value.get::<RdpState>().unwrap_or_default();
                    Some(has_session(state))
                })
                .sync_create()
                .build();
            self.rdpwidget
                .bind_property::<adw::SplitButton>(
                    "state",
                    self.adddestinationbutton.as_ref(),
                    "visible",
                )
                .transform_to(|_binding, value: glib::Value| {
                    let state = value.get::<RdpState>().unwrap_or_default();
                    Some(!has_session(state))
                })
                .sync_create()
                .build();
            self.rdpwidget
                .bind_property::<gtk::Button>("state", self.fullscreenbutton.as_ref(), "visible")
                .transform_to(|_binding, value: glib::Value| {
                    let state = value.get::<RdpState>().unwrap_or_default();
                    Some(state == RdpState::Connected)
                })
                .sync_create()
                .build();
            self.obj()
                .bind_property::<LlFullscreenBar>("title", self.fullscreen_bar.as_ref(), "title")
                .sync_create()
                .build();

            // Hide the headerbar and reveal the auto-hiding control bar while
            // fullscreen; restore the headerbar when leaving fullscreen.
            self.obj().connect_fullscreened_notify(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |obj| {
                    let fullscreen = obj.is_fullscreen();
                    window.headerbar.set_visible(!fullscreen);
                    if fullscreen {
                        window.fullscreen_bar.reveal();
                    } else {
                        window.fullscreen_bar.hide();
                    }
                }
            ));

            self.rdpwidget.connect_state_notify(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |widget| {
                    let obj = window.obj();
                    let n = window.destinations_page.list_model().n_items();
                    window
                        .stack
                        .set_visible_child_name(stack_page(widget.state(), n));
                    let state = widget.state();
                    if state == RdpState::Connected || state == RdpState::Connecting {
                        widget.queue_resize_to_logical_size(
                            window.stack.width(),
                            window.stack.height(),
                        );
                    }
                    window.update_reconnect_page();
                    // An interrupted session is still a session: keep the
                    // destination, the title and fullscreen while it is being
                    // restored.
                    if has_session(state) {
                        let display_title = obj
                            .connection_controller()
                            .current_display_title()
                            .unwrap_or_else(|| gettext("Long Lens"));
                        obj.set_title(Some(&display_title));
                    } else {
                        obj.connection_controller().clear_current();
                        obj.set_title(Some(&gettext("Long Lens")));
                        if obj.is_fullscreen() {
                            obj.unfullscreen();
                        }
                    }
                    let options = (state == RdpState::Connected)
                        .then(|| obj.connection_controller().current_destination())
                        .flatten()
                        .map(|destination| destination.connection_options());
                    obj.set_connection_options_actions(options);
                }
            ));
            for property in [
                "reconnect-attempt",
                "reconnect-seconds-left",
                "reconnect-restores-session",
            ] {
                self.rdpwidget.connect_notify_local(
                    Some(property),
                    glib::clone!(
                        #[weak(rename_to = window)]
                        self,
                        move |_, _| window.update_reconnect_page()
                    ),
                );
            }

            let model = self.destinations_page.list_model();
            self.stack
                .set_visible_child_name(stack_page(RdpState::default(), model.n_items()));
            self.stack.connect_notify_local(
                Some("width"),
                glib::clone!(
                    #[weak(rename_to = window)]
                    self,
                    move |stack, _| {
                        let state = window.rdpwidget.state();
                        if state == RdpState::Connected || state == RdpState::Connecting {
                            window
                                .rdpwidget
                                .queue_resize_to_logical_size(stack.width(), stack.height());
                        }
                    }
                ),
            );
            self.stack.connect_notify_local(
                Some("height"),
                glib::clone!(
                    #[weak(rename_to = window)]
                    self,
                    move |stack, _| {
                        let state = window.rdpwidget.state();
                        if state == RdpState::Connected || state == RdpState::Connecting {
                            window
                                .rdpwidget
                                .queue_resize_to_logical_size(stack.width(), stack.height());
                        }
                    }
                ),
            );
            model.connect_items_changed(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |model, _, _, _| {
                    let state = window.rdpwidget.state();
                    window
                        .stack
                        .set_visible_child_name(stack_page(state, model.n_items()));
                }
            ));
            self.connection_controller
                .set(ConnectionController::new(
                    self.destinations_page.destinations_store(),
                    &self.rdpwidget,
                ))
                .expect("Could not set connection controller");
            self.obj().setup_actions();
            self.obj().set_connection_options_actions(None);
            self.obj().populate_menu();
            self.rdpwidget.register_key_controller_on(&*self.obj());
        }
    }
    impl WidgetImpl for LongLensWindow {}
    impl WindowImpl for LongLensWindow {
        fn close_request(&self) -> glib::Propagation {
            // Closing while a session is interrupted loses nothing: the remote
            // session survives on the server, so only confirm for a live one.
            let state = self.rdpwidget.state();
            if state != RdpState::Connected && state != RdpState::Connecting {
                self.rdpwidget.disconnect();
                return self.parent_close_request();
            }

            let dialog = adw::AlertDialog::new(
                Some(&gettext("Disconnect?")),
                Some(&gettext(
                    "You are currently connected to a remote session. Do you want to disconnect and close?",
                )),
            );
            dialog.add_response("cancel", &gettext("Cancel"));
            dialog.add_response("disconnect", &gettext("Disconnect"));
            dialog.set_response_appearance("disconnect", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("disconnect"));
            dialog.set_close_response("cancel");

            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = window)]
                self,
                async move {
                    let response = dialog.choose_future(Some(&*window.obj())).await;
                    if response == "disconnect" {
                        window.rdpwidget.disconnect();
                        window.obj().destroy();
                    }
                }
            ));

            glib::Propagation::Stop
        }
    }
    impl ApplicationWindowImpl for LongLensWindow {}
    impl AdwApplicationWindowImpl for LongLensWindow {}
}

glib::wrapper! {
    pub struct LongLensWindow(ObjectSubclass<imp::LongLensWindow>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl LongLensWindow {
    pub fn new<P: IsA<gtk::Application>>(application: &P) -> Self {
        glib::Object::builder()
            .property("application", application)
            .build()
    }

    fn populate_menu(&self) {
        if let Some(popover) = self
            .imp()
            .primarymenubutton
            .popover()
            .and_downcast::<gtk::PopoverMenu>()
        {
            let theme_selector = LlThemeSelector::new();
            popover.add_child(&theme_selector, "theme");
        }
    }

    fn setup_actions(&self) {
        let defaults = ConnectionOptions::default();
        self.add_connection_option_action("clipboard-sync", defaults.clipboard_enabled);
        self.add_connection_option_action("forward-unicode", defaults.forward_unicode);
        self.add_connection_option_action(
            "inhibit-system-shortcuts",
            defaults.inhibit_system_shortcuts,
        );

        let action_connect = gio::ActionEntry::builder("connect")
            .parameter_type(Some(glib::VariantTy::new("s").unwrap()))
            .activate(move |window: &Self, _action, parameter| {
                let uuid: String = parameter.unwrap().get().unwrap();
                let (width, height) = window.initial_rdp_size();
                window
                    .connection_controller()
                    .connect_by_uuid(window, uuid, width, height);
            })
            .build();

        let action_add_from_rdp = gio::ActionEntry::builder("add-from-rdp-file")
            .activate(move |window: &Self, _action, _parameter| {
                let filter = gtk::FileFilter::new();
                filter.set_name(Some(&gettext("RDP Files")));
                filter.add_pattern("*.rdp");
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);

                let dialog = gtk::FileDialog::builder()
                    .title(gettext("Open .rdp File"))
                    .filters(&filters)
                    .default_filter(&filter)
                    .build();
                dialog.open(
                    Some(window),
                    gio::Cancellable::NONE,
                    glib::clone!(
                        #[weak]
                        window,
                        move |result| {
                            let Ok(file) = result else {
                                return;
                            };
                            match file.path().as_deref().and_then(crate::rdp_file::parse_file) {
                                Some(conn) => window.show_add_from_rdp(conn),
                                None => window.show_rdp_file_error(),
                            }
                        }
                    ),
                );
            })
            .build();

        self.add_action_entries([action_connect, action_add_from_rdp]);
    }

    fn add_connection_option_action(&self, name: &str, initial_state: bool) {
        let action = gio::SimpleAction::new_stateful(name, None, &initial_state.to_variant());
        let window = self.downgrade();
        action.connect_activate(move |action, _| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let current = action
                .state()
                .and_then(|state| state.get::<bool>())
                .unwrap_or(false);
            action.set_state(&(!current).to_variant());
            window.apply_connection_options_actions();
        });
        self.add_action(&action);
    }

    fn apply_connection_options_actions(&self) {
        let options = ConnectionOptions {
            clipboard_enabled: self.connection_option_action_state("clipboard-sync"),
            forward_unicode: self.connection_option_action_state("forward-unicode"),
            inhibit_system_shortcuts: self
                .connection_option_action_state("inhibit-system-shortcuts"),
        };
        self.connection_controller()
            .apply_runtime_connection_options(options);
    }

    fn connection_option_action_state(&self, name: &str) -> bool {
        self.lookup_action(name)
            .and_downcast::<gio::SimpleAction>()
            .and_then(|action| action.state())
            .and_then(|state| state.get::<bool>())
            .unwrap_or(false)
    }

    fn set_connection_options_actions(&self, options: Option<ConnectionOptions>) {
        let enabled = options.is_some();
        let options = options.unwrap_or_default();
        for (name, state) in [
            ("clipboard-sync", options.clipboard_enabled),
            ("forward-unicode", options.forward_unicode),
            ("inhibit-system-shortcuts", options.inhibit_system_shortcuts),
        ] {
            if let Some(action) = self.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_state(&state.to_variant());
                action.set_enabled(enabled);
            }
        }
    }

    /// Open the Add Destination dialog pre-filled from a parsed `.rdp` file.
    pub fn show_add_from_rdp(&self, conn: crate::rdp_file::RdpConnection) {
        self.imp()
            .destinations_page
            .show_add_dialog_with(conn.name, conn.hostname, conn.username);
    }

    fn show_rdp_file_error(&self) {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Could not open .rdp file")),
            Some(&gettext(
                "The file could not be read or contains no valid connection.",
            )),
        );
        dialog.add_response("close", &gettext("Close"));
        dialog.present(Some(self));
    }

    fn connection_controller(&self) -> Rc<ConnectionController> {
        self.imp()
            .connection_controller
            .get()
            .expect("connection controller should be set")
            .clone()
    }

    fn initial_rdp_size(&self) -> (u16, u16) {
        let w = self.imp().stack.width();
        let h = self.imp().stack.height();
        let width = if w > 0 { w as u16 } else { 1280 };
        let height = if h > 0 { h as u16 } else { 800 };
        (width, height)
    }
}
