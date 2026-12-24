// SPDX-License-Identifier: Apache-2.0

use serde_json::Value;

use crate::error::{Error, Result};
use crate::rcl::RclClient;

/// Convert the tool's `core` argument into the `CO` tag value.
///
/// Negative values mean "no explicit core" and are not sent; the argument is
/// still echoed by the tool result.
pub fn send_core(core: Option<i16>) -> Option<u16> {
    core.filter(|value| *value >= 0).map(|value| value as u16)
}

/// Resolve the tool's `core` argument for the wire.
///
/// `None` and negative values mean "no explicit core" (nothing is sent, and
/// the frozen convention echoes the raw argument instead). Values in
/// `0..=i16::MAX` are sent as the `CO` tag; anything above `i16::MAX` is an
/// argument error rather than a silent `as` truncation.
pub fn resolve_core(value: Option<i64>) -> Result<Option<i16>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value < 0 {
        return Ok(None);
    }
    i16::try_from(value).map(Some).map_err(|_| {
        Error::InvalidArgument("register tools require 'core' between 0 and 32767".to_owned())
    })
}

/// Choose the `core` value echoed by a register result.
///
/// An explicit argument wins; otherwise the core decoded from the register
/// object is used.
pub fn core_echo(argument: Option<i64>, object: Option<u16>) -> Option<i64> {
    argument.or_else(|| object.map(i64::from))
}

/// Decode the core focus reported by `CORE()`.
///
/// The wire result is a decimal with one trailing dot; the practice decoder
/// turns `0.` into the number `0`, but a server handing back the raw text
/// still decodes. Cores are non-negative and at most `i16::MAX`; anything
/// else (other JSON types, non-numeric text) is not a usable focus and
/// returns `None` rather than silently becoming core 0.
pub fn focus_from_value(value: &Value) -> Option<i16> {
    match value {
        Value::Number(_) => value
            .as_i64()
            .and_then(|focus| i16::try_from(focus).ok())
            .filter(|focus| *focus >= 0),
        Value::String(text) => text
            .trim()
            .trim_end_matches('.')
            .parse::<i16>()
            .ok()
            .filter(|focus| *focus >= 0),
        _ => None,
    }
}

/// Query PowerView's current core focus with `CORE()`.
///
/// Live-verified on R.2023.02 (A53 SMP): `CORE()` evaluates to the focus
/// core as a decimal with one trailing dot (`0.`). A focus that cannot be
/// queried or decoded makes a cross-core SPR access fail loudly instead of
/// silently reading the focus core while labeling it with the requested
/// core.
async fn current_core_focus(client: &mut RclClient) -> Result<i16> {
    let value = client.evaluate("CORE()").await.map_err(|error| {
        Error::Register(format!(
            "cross-core SPR access could not query the current core focus (CORE()): {error}"
        ))
    })?;
    focus_from_value(&value).ok_or_else(|| {
        Error::Register(format!(
            "cross-core SPR access could not decode the core focus reported by CORE(): {value}"
        ))
    })
}

/// Switch PowerView's core focus to `core` for an SPR access.
///
/// Live-verified on R.2023.02 A53 SMP (bug #9): SPR access-class expressions
/// (`d.l`/`d.q(spr:…)`) always follow the debugger's *current* core focus —
/// the register object's `CO` tag has no effect on that path (unlike window
/// register reads, which honor `CO`). An explicit `core` therefore queries
/// the focus with `CORE()` and switches with `CORE <n>.`; the returned value
/// is the previous focus, which the caller must pass to
/// [`restore_core_focus`] after the access — including on its error paths.
/// `None` means no switch happened (no explicit core, or the focus already
/// matched) and nothing needs restoring.
pub(super) async fn switch_core_focus(
    client: &mut RclClient,
    core: Option<i16>,
) -> Result<Option<i16>> {
    let Some(core) = core else {
        return Ok(None);
    };

    let focus = current_core_focus(client).await?;
    if focus == core {
        return Ok(None);
    }

    client
        .execute(&format!("CORE {core}."))
        .await
        .map_err(|error| {
            Error::Register(format!(
                "switching the core focus to core {core} for the SPR access failed: {error}"
            ))
        })?;
    Ok(Some(focus))
}

/// Return PowerView's core focus to `previous` after an SPR access.
///
/// A failed restore stays failed and is dropped, matching the `Frame.Down`
/// restore behavior in `backtrace`: the access result is more informative
/// than the restore failure, and later tools observe the switched focus
/// rather than a silently inconsistent session.
pub(super) async fn restore_core_focus(client: &mut RclClient, previous: Option<i16>) {
    if let Some(focus) = previous {
        let _ = client.execute(&format!("CORE {focus}.")).await;
    }
}
