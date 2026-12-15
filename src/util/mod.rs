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

use std::path::{Path, PathBuf};

pub use hex::{ascii_repr, hex_decode, hex_dump, hex_value, parse_int};
pub use pdf::PdfCache;
pub use typed::{decode_typed, dtype_width, encode_typed};

/// Re-render a path with the host platform's native separators.
///
/// `PathBuf::join` keeps the separator bytes of its argument verbatim, so a
/// relative path spelled with `/` (as callers commonly do) yields a
/// mixed-separator value on Windows (`C:\t32\demo/x.per`). Rebuilding from
/// [`Path::components`] normalizes the separators without resolving `.`/`..`,
/// touching the filesystem, or expanding symlinks — it is a lexical
/// re-render, not canonicalization.
pub fn normalize_path(path: &Path) -> PathBuf {
    path.components().collect()
}

/// Expand a leading `~`, `~/`, or Windows-style `~\` using the current
/// user's home directory.
///
/// Only the conventional Unix shorthand is expanded; `~user/...` and a bare
/// relative path are returned unchanged. If the home directory cannot be
/// determined, the input is returned unchanged rather than failing.
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_directory().unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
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
