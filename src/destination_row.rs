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

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, glib};

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(resource = "/de/f1ori/longlens/ui/destination_row.ui")]
    pub struct LlDestinationRow {
        #[template_child]
        pub context_menu: TemplateChild<gtk::PopoverMenu>,
    }

    #[gtk::template_callbacks]
    impl LlDestinationRow {
        #[template_callback]
        fn handle_secondary_click_pressed(
            &self,
            _n_press: i32,
            x: f64,
            y: f64,
            gesture: &gtk::GestureClick,
        ) {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            self.obj().show_context_menu(Some((x, y)));
        }

        #[template_callback]
        fn handle_long_press_pressed(&self, x: f64, y: f64, gesture: &gtk::GestureLongPress) {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            self.obj().show_context_menu(Some((x, y)));
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LlDestinationRow {
        const NAME: &'static str = "LlDestinationRow";
        type Type = super::LlDestinationRow;
        type ParentType = adw::ActionRow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            // Keyboard access to the context menu.
            for (key, modifiers) in [
                (gdk::Key::F10, gdk::ModifierType::SHIFT_MASK),
                (gdk::Key::Menu, gdk::ModifierType::empty()),
            ] {
                klass.add_binding(key, modifiers, |row| {
                    row.show_context_menu(None);
                    glib::Propagation::Stop
                });
            }
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for LlDestinationRow {
        fn constructed(&self) {
            self.parent_constructed();
            self.context_menu.set_parent(&*self.obj());
        }

        fn dispose(&self) {
            self.context_menu.unparent();
        }
    }
    impl WidgetImpl for LlDestinationRow {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.context_menu.present();
        }
    }
    impl ListBoxRowImpl for LlDestinationRow {}
    impl PreferencesRowImpl for LlDestinationRow {}
    impl ActionRowImpl for LlDestinationRow {}
}

glib::wrapper! {
    pub struct LlDestinationRow(ObjectSubclass<imp::LlDestinationRow>)
        @extends adw::ActionRow, adw::PreferencesRow, gtk::ListBoxRow, gtk::Widget,
        @implements gtk::Accessible, gtk::Actionable, gtk::Buildable, gtk::ConstraintTarget;
}

impl LlDestinationRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Pop up the context menu, pointing at `position` (row coordinates) or,
    /// when opened from the keyboard, at the row itself.
    pub fn show_context_menu(&self, position: Option<(f64, f64)>) {
        let menu = &self.imp().context_menu;
        let rect = match position {
            Some((x, y)) => gdk::Rectangle::new(x as i32, y as i32, 1, 1),
            None => gdk::Rectangle::new(0, 0, self.width(), self.height()),
        };
        menu.set_pointing_to(Some(&rect));
        menu.popup();
    }
}
