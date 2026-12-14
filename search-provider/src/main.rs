/*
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

//! GNOME Shell search provider for Long Lens.
//!
//! A separate, minimal process so that searching does not start the full GTK
//! app. It owns `<APP_ID>.SearchProvider`, reads the destinations file on every
//! query (so it never holds stale state), exits when idle, and hands activation
//! over to the app through `org.freedesktop.Application`.

#[allow(dead_code)]
#[path = "../../src/config.rs"]
mod config;
mod search;

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;

use gio::glib;
use gio::prelude::*;
use serde::Deserialize;

use config::APP_ID;

const OBJECT_PATH: &str = "/de/f1ori/longlens/SearchProvider";

/// How long the process lingers after the last call before it exits.
const INACTIVITY_TIMEOUT_MS: u32 = 10_000;

const SEARCH_PROVIDER_XML: &str = r#"<node>
  <interface name="org.gnome.Shell.SearchProvider2">
    <method name="GetInitialResultSet">
      <arg type="as" name="terms" direction="in"/>
      <arg type="as" name="results" direction="out"/>
    </method>
    <method name="GetSubsearchResultSet">
      <arg type="as" name="previous_results" direction="in"/>
      <arg type="as" name="terms" direction="in"/>
      <arg type="as" name="results" direction="out"/>
    </method>
    <method name="GetResultMetas">
      <arg type="as" name="identifiers" direction="in"/>
      <arg type="aa{sv}" name="metas" direction="out"/>
    </method>
    <method name="ActivateResult">
      <arg type="s" name="identifier" direction="in"/>
      <arg type="as" name="terms" direction="in"/>
      <arg type="u" name="timestamp" direction="in"/>
    </method>
    <method name="LaunchSearch">
      <arg type="as" name="terms" direction="in"/>
      <arg type="u" name="timestamp" direction="in"/>
    </method>
  </interface>
</node>"#;

/// The fields of a stored destination the search needs; serde skips the rest.
#[derive(Deserialize)]
struct Destination {
    #[serde(default)]
    uuid: String,
    #[serde(default)]
    name: String,
    hostname: String,
    username: String,
}

fn load_destinations() -> Vec<Destination> {
    let path = glib::user_data_dir().join(APP_ID).join("data.json");
    File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader(BufReader::new(file)).ok())
        .unwrap_or_default()
}

fn search(terms: &[String]) -> Vec<String> {
    load_destinations()
        .into_iter()
        .filter(|d| !d.uuid.is_empty())
        .filter(|d| search::matches(terms, &d.name, &d.hostname, &d.username))
        .map(|d| d.uuid)
        .collect()
}

fn result_metas(identifiers: &[String]) -> Vec<HashMap<String, glib::Variant>> {
    let destinations = load_destinations();
    identifiers
        .iter()
        .filter_map(|id| destinations.iter().find(|d| &d.uuid == id))
        .map(|dest| {
            let name = search::display_name(&dest.name, &dest.hostname);
            let description = format!("Connect to {}@{}", dest.username, dest.hostname);
            HashMap::from([
                ("id".to_string(), dest.uuid.to_variant()),
                ("name".to_string(), name.to_variant()),
                ("description".to_string(), description.to_variant()),
                ("gicon".to_string(), "network-server-symbolic".to_variant()),
            ])
        })
        .collect()
}

/// The object path GApplication exports the app's actions on, derived from
/// its application id.
fn app_object_path() -> String {
    format!("/{}", APP_ID.replace('.', "/").replace('-', "_"))
}

/// Calls `method` of `org.freedesktop.Application` on the app, which D-Bus
/// starts if it is not running. Holds this process until the call returns.
fn call_app(app: &gio::Application, conn: &gio::DBusConnection, method: &str, params: glib::Variant) {
    let guard = app.hold();
    let method_name = method.to_string();
    conn.call(
        Some(APP_ID),
        &app_object_path(),
        "org.freedesktop.Application",
        method,
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        None::<&gio::Cancellable>,
        move |result| {
            drop(guard);
            if let Err(error) = result {
                eprintln!("Could not call {method_name} on {APP_ID}: {error}");
            }
        },
    );
}

fn register_search_provider(app: &gio::Application, conn: &gio::DBusConnection) {
    let node_info =
        gio::DBusNodeInfo::for_xml(SEARCH_PROVIDER_XML).expect("Valid search provider XML");
    let interface_info = node_info
        .lookup_interface("org.gnome.Shell.SearchProvider2")
        .expect("Interface defined in XML");

    let app = app.clone();
    conn.register_object(OBJECT_PATH, &interface_info)
        .method_call(move |conn, _sender, _path, _iface, method, params, invocation| {
            // Each call restarts the inactivity timeout.
            let _guard = app.hold();
            let platform_data = HashMap::<String, glib::Variant>::new();

            match method {
                "GetInitialResultSet" => {
                    let terms: Vec<String> = params.child_value(0).get().unwrap_or_default();
                    invocation.return_value(Some(&(search(&terms),).to_variant()));
                }
                "GetSubsearchResultSet" => {
                    let terms: Vec<String> = params.child_value(1).get().unwrap_or_default();
                    invocation.return_value(Some(&(search(&terms),).to_variant()));
                }
                "GetResultMetas" => {
                    let identifiers: Vec<String> =
                        params.child_value(0).get().unwrap_or_default();
                    invocation.return_value(Some(&(result_metas(&identifiers),).to_variant()));
                }
                "ActivateResult" => {
                    let identifier: String = params.child_value(0).get().unwrap_or_default();
                    let args = vec![identifier.to_variant()];
                    call_app(
                        &app,
                        &conn,
                        "ActivateAction",
                        ("connect", args, platform_data).to_variant(),
                    );
                    invocation.return_value(None);
                }
                "LaunchSearch" => {
                    call_app(&app, &conn, "Activate", (platform_data,).to_variant());
                    invocation.return_value(None);
                }
                _ => {
                    invocation.return_gerror(glib::Error::new(
                        gio::DBusError::UnknownMethod,
                        &format!("Unknown method: {method}"),
                    ));
                }
            }
        })
        .build()
        .expect("Failed to register search provider D-Bus object");
}

fn main() -> glib::ExitCode {
    let app = gio::Application::new(
        Some(&format!("{APP_ID}.SearchProvider")),
        gio::ApplicationFlags::IS_SERVICE,
    );
    app.set_inactivity_timeout(INACTIVITY_TIMEOUT_MS);
    app.connect_startup(|app| {
        if let Some(conn) = app.dbus_connection() {
            register_search_provider(app, &conn);
        }
    });
    app.run()
}
