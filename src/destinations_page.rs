/*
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
use std::cell::Cell;
use std::cell::OnceCell;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use secrecy::ExposeSecret;
use tracing::warn;

use crate::application::LongLensApplication;
use crate::destination_dialog::LongLensDestinationDialog;
use crate::destination_row::LlDestinationRow;
use crate::destination_service::DestinationService;
use crate::model::destination_object::DestinationObject;
use crate::model::destinations::Destinations;

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(resource = "/de/f1ori/longlens/ui/destinations_page.ui")]
    pub struct LlDestinationPage {
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub destinations_list: TemplateChild<gtk::ListBox>,
        pub destinations: OnceCell<Rc<Destinations>>,
    }
    #[gtk::template_callbacks]
    impl LlDestinationPage {
        #[template_callback]
        fn handle_destinationslist_rowactivated(&self, row: &gtk::ListBoxRow) {
            let destination = self
                .obj()
                .list_model()
                .item(row.index() as u32)
                .expect("There needs to be an object at this position.")
                .downcast::<DestinationObject>()
                .expect("The object needs to be a `DestinationObject`.");
            self.obj()
                .activate_action("win.connect", Some(&destination.uuid().to_variant()))
                .expect("win.connect action failed");
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LlDestinationPage {
        const NAME: &'static str = "LlDestinationPage";
        type Type = super::LlDestinationPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for LlDestinationPage {
        fn constructed(&self) {
            self.parent_constructed();
            let destinations = LongLensApplication::default().destinations();
            let model = destinations.model();
            self.destinations
                .set(destinations)
                .expect("Could not set destinations");
            let page = self.obj();
            self.destinations_list.bind_model(
                Some(&model),
                glib::clone!(
                    #[weak]
                    page,
                    #[upgrade_or_panic]
                    move |obj| {
                        let destination_object = obj
                            .downcast_ref::<DestinationObject>()
                            .expect("The object should be of type `DestinationObject`.");
                        let row = page.create_destination_row(destination_object);
                        row.upcast()
                    }
                ),
            );
        }
    }
    impl WidgetImpl for LlDestinationPage {}
    impl BinImpl for LlDestinationPage {}
}

glib::wrapper! {
    pub struct LlDestinationPage(ObjectSubclass<imp::LlDestinationPage>)
        @extends gtk::Widget, adw::Bin,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LlDestinationPage {
    /// The backing list model, exposed for the window's stack-page logic and
    /// the `win.connect` lookup.
    pub fn list_model(&self) -> gio::ListStore {
        self.destinations_store().model()
    }

    /// The shared destinations store that owns the model and persistence.
    pub(crate) fn destinations_store(&self) -> Rc<Destinations> {
        self.imp()
            .destinations
            .get()
            .expect("`destinations` should be set in `set_destinations`.")
            .clone()
    }

    fn create_destination_row(&self, destination_object: &DestinationObject) -> LlDestinationRow {
        let row = LlDestinationRow::new();

        destination_object
            .bind_property("display-title", &row, "title")
            .sync_create()
            .build();
        destination_object
            .bind_property("display-subtitle", &row, "subtitle")
            .sync_create()
            .build();

        let actions = gio::SimpleActionGroup::new();
        let edit_action = gio::ActionEntry::builder("edit")
            .activate(glib::clone!(
                #[weak]
                destination_object,
                #[weak(rename_to = page)]
                self,
                move |_: &gio::SimpleActionGroup, _, _| page.show_edit_dialog(&destination_object)
            ))
            .build();
        let duplicate_action = gio::ActionEntry::builder("duplicate")
            .activate(glib::clone!(
                #[weak]
                destination_object,
                #[weak(rename_to = page)]
                self,
                move |_: &gio::SimpleActionGroup, _, _| {
                    page.show_duplicate_dialog(&destination_object)
                }
            ))
            .build();
        let delete_action = gio::ActionEntry::builder("delete")
            .activate(glib::clone!(
                #[weak]
                destination_object,
                #[weak(rename_to = page)]
                self,
                move |_: &gio::SimpleActionGroup, _, _| page
                    .delete_destination(&destination_object)
            ))
            .build();
        actions.add_action_entries([edit_action, duplicate_action, delete_action]);
        row.insert_action_group("row", Some(&actions));

        row
    }

    fn show_edit_dialog(&self, destination_object: &DestinationObject) {
        let service = DestinationService::new(self.destinations_store());
        let dialog = LongLensDestinationDialog::new();
        dialog.imp().nameentry.set_text(&destination_object.name());
        dialog
            .imp()
            .hostnameentry
            .set_text(&destination_object.hostname());
        dialog
            .imp()
            .usernameentry
            .set_text(&destination_object.username());
        dialog.set_connection_options(destination_object.connection_options());
        dialog.set_edit_mode(true);
        dialog.set_on_save(glib::clone!(
            #[weak]
            destination_object,
            #[weak(rename_to = page)]
            self,
            #[strong]
            service,
            #[upgrade_or_default]
            move |form_data, connect_after_save| {
                let uuid = destination_object.uuid();
                let Ok(uuid) = service.update_from_form(&uuid, form_data).map_err(|error| {
                    warn!(?error, "Could not update destination");
                    error
                }) else {
                    return;
                };
                if connect_after_save {
                    page.activate_action("win.connect", Some(&uuid.to_variant()))
                        .expect("win.connect action failed");
                }
            }
        ));
        dialog.set_on_delete(glib::clone!(
            #[weak]
            destination_object,
            #[strong]
            service,
            move || {
                let uuid = destination_object.uuid();
                match service.remove(&uuid) {
                    Ok(removed) => service.finish_delete(removed.uuid),
                    Err(error) => warn!(?error, "Could not remove destination"),
                }
            }
        ));
        Self::prefill_password(&dialog, destination_object);
        dialog.present(Some(self));
    }

    /// Open the Add Destination dialog pre-filled with a copy of
    /// `destination_object`, including its connection options and stored
    /// password. The copy gets its own UUID once saved.
    fn show_duplicate_dialog(&self, destination_object: &DestinationObject) {
        let name = destination_object.name();
        let name = if name.is_empty() {
            name
        } else {
            // Translators: Name of a duplicated destination; {} is the original name.
            gettext("{} (Copy)").replace("{}", &name)
        };
        let dialog = self.build_add_dialog(
            name,
            destination_object.hostname(),
            destination_object.username(),
        );
        dialog.set_connection_options(destination_object.connection_options());
        Self::prefill_password(&dialog, destination_object);
        dialog.present(Some(self));
    }

    /// Fill in the stored password of `destination_object`, if any; otherwise
    /// turn off "remember password".
    fn prefill_password(
        dialog: &LongLensDestinationDialog,
        destination_object: &DestinationObject,
    ) {
        glib::spawn_future_local(glib::clone!(
            #[weak]
            dialog,
            #[weak]
            destination_object,
            async move {
                if let Some(pw) =
                    DestinationService::stored_password(&destination_object.uuid()).await
                {
                    dialog.imp().passwordentry.set_text(pw.expose_secret());
                } else {
                    dialog.imp().rememberpasswordswitch.set_active(false);
                }
            }
        ));
    }

    fn delete_destination(&self, destination_object: &DestinationObject) {
        let service = DestinationService::new(self.destinations_store());
        let uuid = destination_object.uuid();
        let removed = match service.remove(&uuid) {
            Ok(removed) => Rc::new(removed),
            Err(error) => {
                warn!(?error, "Could not remove destination");
                return;
            }
        };

        let undone = Rc::new(Cell::new(false));
        let toast = adw::Toast::new(&gettext("Destination deleted"));
        toast.set_button_label(Some(&gettext("Undo")));

        toast.connect_button_clicked(glib::clone!(
            #[strong]
            service,
            #[strong]
            undone,
            #[strong]
            removed,
            move |_| {
                undone.set(true);
                if let Err(error) = service.restore((*removed).clone()) {
                    warn!(?error, "Could not restore destination");
                }
            }
        ));

        toast.connect_dismissed(glib::clone!(
            #[strong]
            service,
            #[strong]
            undone,
            #[strong]
            removed,
            move |_| {
                // The destination is already gone from the store; only the
                // stored password remains to be cleaned up if not undone.
                if !undone.get() {
                    service.finish_delete(removed.uuid.clone());
                }
            }
        ));

        self.imp().toast_overlay.add_toast(toast);
    }

    pub fn show_add_dialog(&self) {
        self.show_add_dialog_with(String::new(), String::new(), String::new());
    }

    /// Show the Add Destination dialog pre-filled with the given values, e.g.
    /// from a parsed `.rdp` file. Empty strings leave the corresponding fields blank.
    pub fn show_add_dialog_with(&self, name: String, hostname: String, username: String) {
        self.build_add_dialog(name, hostname, username)
            .present(Some(self));
    }

    fn build_add_dialog(
        &self,
        name: String,
        hostname: String,
        username: String,
    ) -> LongLensDestinationDialog {
        let dialog = LongLensDestinationDialog::new();
        dialog.imp().nameentry.set_text(&name);
        dialog.imp().hostnameentry.set_text(&hostname);
        dialog.imp().usernameentry.set_text(&username);
        let service = DestinationService::new(self.destinations_store());
        dialog.set_on_save(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[strong]
            service,
            #[upgrade_or_default]
            move |form_data, connect_after_save| {
                let Ok(uuid) = service.add_from_form(form_data).map_err(|error| {
                    warn!(?error, "Could not add destination");
                    error
                }) else {
                    return;
                };
                if connect_after_save {
                    page.activate_action("win.connect", Some(&uuid.to_variant()))
                        .expect("win.connect action failed");
                }
            }
        ));
        dialog
    }
}
