/* rdp/errors.rs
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

use gettextrs::gettext;

use super::session::{ConnectionError, ErrorKind};

/// Reports why an established session could not be restored.
pub(super) fn friendly_termination_error(error: &ConnectionError) -> String {
    match error.kind {
        ErrorKind::Other => format!(
            "{}\n\n{}",
            gettext("The connection to the server was interrupted and could not be restored."),
            error.message
        ),
        _ => friendly_connection_error(error),
    }
}

pub(super) fn friendly_connection_error(error: &ConnectionError) -> String {
    match error.kind {
        ErrorKind::Credentials => gettext(
            "The username or password is incorrect. Please check your credentials and try again.",
        ),
        ErrorKind::AccessDenied => gettext(
            "Access was denied. The username or password may be incorrect, or this account is not allowed to connect.",
        ),
        ErrorKind::CertificateRejected => gettext("The server certificate was not accepted."),
        ErrorKind::Authentication => format!(
            "{}\n\n{}",
            gettext("Authentication with the server failed."),
            error.message
        ),
        ErrorKind::Other => format!(
            "{}\n\n{}",
            gettext("Could not connect to the server."),
            error.message
        ),
    }
}
