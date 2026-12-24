// SPDX-License-Identifier: Apache-2.0

use crate::error::Error;
use crate::rcl::RclClient;

use super::codec::{RegisterUnit, unit_from_probes};

/// Whether a probe error reflects a transport or target-state condition
/// rather than a definitive answer from the target.
///
/// Probe outcomes are cached for the session, so a timeout, dropped
/// connection, target-running/down rejection, or unknown API status must
/// never be recorded as "this register is CPU": a later call after the
/// transient condition clears would otherwise stay misclassified until the
/// connection is redialed.
fn is_transient_probe_error(error: &Error) -> bool {
    if matches!(
        error,
        Error::Connection(_)
            | Error::Timeout(_)
            | Error::Desync
            | Error::NotConnected
            | Error::Api { .. }
    ) {
        return true;
    }
    let text = error.to_string().to_lowercase();
    [
        "target running",
        "t32_err_std_running",
        "not running",
        "t32_err_std_notrunning",
        "timeout",
        "t32_err_std_failed",
        "failed (113)",
        "t32_err_std_fatal",
        "fatal (255)",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Probe the official PRACTICE functions to classify a register.
///
/// `FPU(<name>)` is tried first, then `VPU(<name>)`; every probe error is
/// ignored and a name for which both fail is a CPU register. Only definitive
/// outcomes are remembered in the session probe cache; transient failures
/// are retried on the next call.
pub(super) async fn probe_unit(client: &mut RclClient, name: &str) -> RegisterUnit {
    // The name is interpolated into a `FPU(name)` / `VPU(name)` expression,
    // and the register tools are Read-class: only plain identifiers are
    // probed, so a hostile name can never turn the probe into arbitrary
    // PRACTICE evaluation. A name that is not an identifier gets the CPU
    // classification both probes failing would give.
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return unit_from_probes(false, false);
    }
    // The classification is session-stable: a cached probe keeps repeated
    // read_all_registers/snapshot calls from spending two evaluates per
    // register again (the cache lives in the client, so a redial starts
    // fresh).
    if let Some((fpu_ok, vpu_ok)) = client.unit_probe(name) {
        return unit_from_probes(fpu_ok, vpu_ok);
    }
    let mut definitive = true;
    let fpu_ok = match client.evaluate(&format!("FPU({name})")).await {
        Ok(_) => true,
        Err(error) => {
            definitive &= !is_transient_probe_error(&error);
            false
        }
    };
    let vpu_ok = if fpu_ok {
        false
    } else {
        match client.evaluate(&format!("VPU({name})")).await {
            Ok(_) => true,
            Err(error) => {
                definitive &= !is_transient_probe_error(&error);
                false
            }
        }
    };
    if definitive {
        client.remember_unit_probe(name, (fpu_ok, vpu_ok));
    }
    unit_from_probes(fpu_ok, vpu_ok)
}

/// Whether a failed register read should trigger the AArch64 fallbacks.
///
/// T32 answers an unknown register name with register-family status 92
/// ("function-specific error FN3"), which [`Error::from_status`] maps to
/// [`Error::RegisterNotFound`]; older paths and mock peers spell it out as
/// "register not found". Both forms must trigger the fallback — live
/// verification showed the FN3 form is what real R.2023.02 targets send.
pub(super) fn is_register_not_found(error: &Error) -> bool {
    matches!(error, Error::RegisterNotFound(_))
        || error
            .to_string()
            .to_lowercase()
            .contains("register not found")
}

/// Whether the target is an AArch64 (A64) core.
///
/// The SPR access class and the `FP` alias only exist on AArch64, so the
/// fallbacks are gated on an ISA probe: a register-object read of `X29`.
/// `X`-named registers only exist on AArch64, and the read uses the very
/// API the fallback retries, so a success is authoritative. The previous
/// probe — evaluating `Register(CurrentEL)` — is rejected by real R.2023.02
/// Cortex-A53 targets ("unknown register name: CURRENTEL"), which made the
/// fallbacks unreachable on live hardware (live-verified bug). A failed
/// probe (target down, running, or a non-AArch64 register-not-found) keeps
/// the original error instead of sending AArch64-only expressions to the
/// wrong target.
pub(crate) async fn target_is_aarch64(client: &mut RclClient) -> bool {
    // The ISA does not change during a session; remembering the probe
    // keeps a later fallback (or another failed register in the same
    // enumeration) from re-reading X29. A transient failure (target down or
    // running, timeout, dropped connection) is not an ISA answer and must
    // not be cached as false, or fallbacks would stay disabled for the rest
    // of the session after the target recovers.
    if let Some(cached) = client.aarch64_probe() {
        return cached;
    }
    match client.read_register_on("X29", None).await {
        Ok(_) => {
            client.remember_aarch64(true);
            true
        }
        Err(error) => {
            if !is_transient_probe_error(&error) {
                client.remember_aarch64(false);
            }
            false
        }
    }
}
