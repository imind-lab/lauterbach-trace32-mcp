// SPDX-License-Identifier: Apache-2.0

//! Shared helpers: hex/byte formatting, typed value conversion, and cached
//! PDF text extraction.
//!
//! These functions are intentionally free of target state: they either
//! transform caller-supplied data or touch the local filesystem, so they can
//! be unit-tested without a debugger connection.

pub mod hex;
pub mod pdf;
pub mod typed;

use std::path::PathBuf;

pub use hex::{ascii_repr, hex_decode, hex_dump, hex_value, parse_int};
pub use pdf::PdfCache;
pub use typed::{decode_typed, dtype_width, encode_typed};

/// Expand a leading `~` or `~/` using the current user's home directory.
///
/// Only the conventional Unix shorthand is expanded; `~user/...` and a bare
/// relative path are returned unchanged. If the home directory cannot be
/// determined, the input is returned unchanged rather than failing.
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_directory().unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home_directory()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

fn home_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}
