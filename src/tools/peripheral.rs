// SPDX-License-Identifier: Apache-2.0

//! Peripheral (PER) description-file tools.
//!
//! `list_per_files` recursively scans `<t32_dir>` for `*.per` files and
//! reports each one's name, path, and size; `load_per_file` resolves a caller
//! path against the installation directory and runs `PER.Program`;
//! `per_read_register` reads a peripheral register through the ordinary memory
//! read path and assembles the bytes as a little-endian integer.
//!
//! Path resolution for `load_per_file` follows the frozen contract: `~` is
//! expanded, absolute paths are used as-is, relative paths are joined to the
//! expanded `<t32_dir>`, and nothing is canonicalized. A missing file is a
//! successful result with `loaded=false`, not a tool error.
//!
//! All three tools require an active session; the listing and file checks only
//! touch the local filesystem but the connection is still verified first.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::model::Address;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};
use crate::util::{expand_tilde, hex_value};

/// Resolve a `load_per_file` path against the installation directory.
///
/// A leading `~` is expanded, an absolute path is returned unchanged, and a
/// relative path is joined to `t32_dir`. Path components are not normalized or
/// canonicalized.
pub fn resolve_per_path(t32_dir: &Path, file_path: &str) -> PathBuf {
    let expanded = expand_tilde(file_path);
    if expanded.is_absolute() {
        expanded
    } else {
        t32_dir.join(expanded)
    }
}

/// One discovered PER file.
struct PerFile {
    name: String,
    path: PathBuf,
    size_kb: u64,
}

/// Recursively collect regular files whose extension is `per`
/// (case-insensitive, matching the `pdf` handling of the documentation
/// tools).
///
/// Directories that cannot be read and entries whose type/metadata cannot be
/// resolved are skipped. Symbolic links are not followed, which keeps the walk
/// loop-free.
fn collect_per_files(directory: &Path, files: &mut Vec<PerFile>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_per_files(&path, files);
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("per"))
        {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            files.push(PerFile {
                name,
                path,
                size_kb: metadata.len() / 1024,
            });
        }
    }
}

/// Fail with [`Error::NotConnected`] unless a session is open, without holding
/// the client mutex beyond the check.
async fn ensure_connected(context: &ToolContext) -> Result<()> {
    let slot = context.client.lock().await;
    if slot.is_none() {
        return Err(Error::NotConnected);
    }
    Ok(())
}

/// Recursively list PER files, optionally filtered by a file-name substring.
pub fn list_per_files(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        ensure_connected(&context).await?;
        let args = Args::new(arguments);
        let filter = args.s("filter");

        let mut collected = Vec::new();
        let t32_dir = context.config.t32_dir.clone();
        // The recursive walk is blocking filesystem work; keep it off the
        // async runtime (CLAUDE.md rule 3).
        let mut walked = tokio::task::spawn_blocking(move || {
            let mut walked = Vec::new();
            collect_per_files(&t32_dir, &mut walked);
            walked
        })
        .await
        .map_err(|error| Error::Connection(format!("PER scan task failed: {error}")))?;
        collected.append(&mut walked);
        collected.sort_by(|left, right| {
            left.name
                .as_bytes()
                .cmp(right.name.as_bytes())
                .then_with(|| left.path.cmp(&right.path))
        });

        let mut files = Vec::new();
        for file in collected {
            if let Some(filter) = &filter
                && !file.name.to_lowercase().contains(&filter.to_lowercase())
            {
                continue;
            }
            files.push(json!({
                "name": file.name,
                "path": file.path.to_string_lossy().into_owned(),
                "size_kb": file.size_kb,
                "title": "",
            }));
        }
        let total = files.len();
        Ok(ToolOutput::Json(json!({"files": files, "total": total})))
    })
}

/// Load one PER file into TRACE32.
pub fn load_per_file(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        // The filesystem probe must not hold the per-instance connection
        // mutex (the `ensure_connected` pattern): a slow or cold directory
        // would block every other tool call on the instance while nothing
        // uses the session.
        ensure_connected(&context).await?;

        let args = Args::new(arguments);
        let file_path = args.required_s("load_per_file", "file_path")?;
        let resolved =
            crate::util::normalize_path(&resolve_per_path(&context.config.t32_dir, &file_path));
        let resolved_text = resolved.to_string_lossy();
        if resolved_text.chars().any(char::is_control) {
            return Err(Error::InvalidArgument(
                "load_per_file path must not contain control characters".to_owned(),
            ));
        }

        let probe = resolved.clone();
        let is_file = tokio::task::spawn_blocking(move || probe.is_file())
            .await
            .map_err(|error| Error::Connection(format!("PER file check task failed: {error}")))?;

        if !is_file {
            // A missing file is a successful result, not a tool error.
            return Ok(ToolOutput::Json(json!({
                "error": format!("File not found: {}", resolved.display()),
                "loaded": false,
            })));
        }

        // Quote the resolved path so spaces and other PRACTICE metacharacters
        // in the file name are taken literally; inner quotes are doubled per
        // PRACTICE's escape convention.
        let quoted = format!(
            "PER.Program \"{}\"",
            crate::tools::practice::escape_quotes(&resolved_text)
        );
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        client.execute(&quoted).await?;
        Ok(ToolOutput::Json(json!({
            "file": resolved.to_string_lossy().into_owned(),
            "loaded": true,
        })))
    })
}

/// Read a peripheral register and combine the bytes little-endian.
pub fn per_read_register(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("per_read_register", "address")?;
        let address = Address::parse(&address_text)?;

        let access_width = args.s("access_width").unwrap_or_else(|| "long".to_owned());
        let width: u32 = match access_width.as_str() {
            "byte" => 1,
            "word" => 2,
            "long" => 4,
            // Any other spelling is an argument error rather than a silent
            // 4-byte long (the schema already constrains the allowed values;
            // this hardens non-conforming input).
            _ => {
                return Err(Error::InvalidArgument(
                    "per_read_register 'access_width' must be one of byte, word, long".to_owned(),
                ));
            }
        };

        let data = client.read_memory(&address, width).await?;
        // A short read must not fold into a value: the missing high bytes
        // would read as zero and the tool would report a plausible but wrong
        // register. read_memory surfaces genuine access errors itself; only
        // a truncated success lands here.
        if data.len() < width as usize {
            return Err(Error::MemoryRead(format!(
                "PER register read at {address_text} returned {} of {width} bytes",
                data.len()
            )));
        }
        let value = data
            .iter()
            .take(8)
            .enumerate()
            .fold(0u64, |value, (index, byte)| {
                value | (u64::from(*byte) << (8 * index))
            });

        Ok(ToolOutput::Json(json!({
            "access_width": access_width,
            "address": address_text,
            "hex": hex_value(value),
            "value": value,
        })))
    })
}

/// The peripheral tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "list_per_files",
            handler: list_per_files,
        },
        ToolDef {
            name: "load_per_file",
            handler: load_per_file,
        },
        ToolDef {
            name: "per_read_register",
            handler: per_read_register,
        },
    ]
}
