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

//! Matching destinations against GNOME Shell search terms.

/// Whether a destination matches all search `terms`, case-insensitively.
pub fn matches(terms: &[String], name: &str, hostname: &str, username: &str) -> bool {
    let haystack = format!("{name} {hostname} {username}").to_lowercase();
    terms
        .iter()
        .all(|term| haystack.contains(&term.to_lowercase()))
}

/// The name shown for a destination: its name, or its hostname if unnamed.
pub fn display_name<'a>(name: &'a str, hostname: &'a str) -> &'a str {
    if name.is_empty() { hostname } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_all_terms_case_insensitively() {
        let terms = ["WORK".to_string(), "alice".to_string()];
        assert!(matches(&terms, "Work PC", "pc.example.com", "Alice"));
        assert!(!matches(&terms, "Home PC", "pc.example.com", "Alice"));
    }

    #[test]
    fn display_name_falls_back_to_hostname() {
        assert_eq!(display_name("", "host"), "host");
        assert_eq!(display_name("Name", "host"), "Name");
    }
}
