// SPDX-License-Identifier: Apache-2.0

use crate::error::Error;
use crate::rcl::RclClient;

use super::codec::{RegisterUnit, unit_from_probes};

/// Whether a probe error reflects a transport or target-state condition
/// rather than a definitive answer from the target.
///
/// Probe outcomes are cached for the session, so a timeout, dropped
/// connection, or target-running/down rejection must never be recorded as
/// "this register is CPU": a later call after the transient condition clears
/// would otherwise stay misclassified until the connection is redialed.
///
/// Everything else is a stable answer and is cacheable. That includes the
/// function-specific API statuses `91`/`92`/`93` (`FN2` core range, `FN3`
/// not found, `FN4`): the target answered them for this exact register
/// expression, and the answer does not change while the session lives. Only
/// other unmapped `Error::Api` codes stay transient, because nothing proves
/// the next probe would be answered the same way.
pub(crate) fn is_transient_probe_error(error: &Error) -> bool {
    if matches!(
        error,
        Error::Connection(_) | Error::Timeout(_) | Error::NotConnected
    ) {
        return true;
    }
    if let Error::Api { code, .. } = error {
        // `91..=93` are the function-specific `FN2..FN4` markers the target
        // answers for this register expression; they are stable answers.
        return !matches!(code, 91..=93);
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
/// "register not found". Only register-family errors are scanned for that
/// spelled-out form, so an unrelated error that happens to carry the text
/// cannot misfire into the fallback.
pub(super) fn is_register_not_found(error: &Error) -> bool {
    match error {
        Error::RegisterNotFound(_) => true,
        Error::Register(_) | Error::RegisterParameter(_) => error
            .to_string()
            .to_lowercase()
            .contains("register not found"),
        _ => false,
    }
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

#[cfg(test)]
mod tests {
    use super::{is_register_not_found, is_transient_probe_error};
    use crate::error::Error;

    /// The typed FN3 variant always triggers the fallback.
    #[test]
    fn register_not_found_variant_always_triggers_the_fallback() {
        assert!(is_register_not_found(&Error::RegisterNotFound(
            "ESR_EL1".into()
        )));
    }

    /// Only register-family errors are scanned for the spelled-out form; a
    /// non-register error carrying the same text must NOT trigger the
    /// fallback.
    #[test]
    fn only_register_family_errors_are_scanned_for_the_spelled_out_form() {
        // Register family: the spelled-out form triggers the fallback.
        assert!(is_register_not_found(&Error::Register(
            "register not found: X29".into()
        )));
        // Non-register families: even with the same text, no fallback.
        assert!(!is_register_not_found(&Error::Api {
            code: 92,
            detail: Some("register not found".into())
        }));
        assert!(!is_register_not_found(&Error::Function(
            "register not found".into()
        )));
        assert!(!is_register_not_found(&Error::Command(
            "register not found".into()
        )));
    }

    /// The FN-family API statuses (`FN2` core range, `FN3` not found, `FN4`)
    /// are stable answers from the target and must stay cacheable; treating
    /// every `Error::Api` as transient (the previous behaviour) kept the
    /// register unit/ISA probes from ever caching a definitive result.
    #[test]
    fn fn_family_api_statuses_are_definitive_outcomes() {
        for code in [91u8, 92, 93] {
            assert!(
                !is_transient_probe_error(&Error::Api { code, detail: None }),
                "status {code} is a definitive target answer"
            );
        }
    }

    /// An unmapped status proves nothing about the next probe, so it stays
    /// transient; so do every transport and target-state condition.
    #[test]
    fn transport_and_target_state_conditions_stay_transient() {
        assert!(is_transient_probe_error(&Error::Api {
            code: 200,
            detail: Some("unexpected reply".into())
        }));
        assert!(is_transient_probe_error(&Error::Connection(
            "socket closed".into()
        )));
        assert!(is_transient_probe_error(&Error::Timeout("late".into())));
        assert!(is_transient_probe_error(&Error::NotConnected));
        assert!(is_transient_probe_error(&Error::Function(
            "target running (T32_ERR_STD_RUNNING)".into()
        )));
        assert!(is_transient_probe_error(&Error::Function(
            "target not running (T32_ERR_STD_NOTRUNNING)".into()
        )));
        assert!(is_transient_probe_error(&Error::Function(
            "T32_ERR_STD_FATAL (255)".into()
        )));
    }

    /// Register-level answers about the register itself are definitive.
    #[test]
    fn register_family_answers_are_cacheable() {
        assert!(!is_transient_probe_error(&Error::RegisterNotFound(
            "ESR_EL1".into()
        )));
        assert!(!is_transient_probe_error(&Error::RegisterParameter(
            "the requested core id exceeds the number of cores on this target".into()
        )));
    }
}
