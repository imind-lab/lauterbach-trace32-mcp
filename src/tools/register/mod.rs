// SPDX-License-Identifier: Apache-2.0

//! Register read/write tools.
//!
//! The Remote API register object carries no unit, so `read_register`
//! classifies a register with the official PRACTICE probes in order:
//! `FPU(<name>)` success means FPU, otherwise `VPU(<name>)` success means VPU,
//! otherwise CPU. Probe failures are ignored.
//!
//! On AArch64 the register window only lists CPU/FPU/VPU registers. When the
//! object error says `register not found`, `read_register` retries the frozen
//! `FP` → `X29` alias and the known system registers through the SPR access
//! class (`d.l`/`d.q(spr:0x…)`); `CurrentEL` returns the frozen conclusion
//! instead, and every other unknown name keeps the original error.
//!
//! Values are decoded as unsigned little-endian integers for CPU/VPU/SPR and
//! as `f32`/`f64` for FPU (non-finite floats become JSON `null`); FPU widths
//! other than R32/R64 fall back to the integer view. `write_register` encodes
//! a JSON number back into 32 or 64 bits and rejects wider registers.

mod codec;
mod focus;
mod probe;
mod read;
mod write;

pub use codec::{
    RegisterUnit, decode_integer_value, decode_register_value, encode_register_value, fp_note,
    next_register_name, register_list_expression, register_object, spr_note, spr_read_expression,
    spr_write_note, unit_from_probes,
};
pub use focus::{core_echo, focus_from_value, resolve_core, send_core};
pub(crate) use probe::target_is_aarch64;
pub(crate) use read::all_registers_value;
pub use read::{read_all_registers, read_register};
pub use write::write_register;

/// Upper bound on the number of names enumerated from `Register.LIST`.
pub const REGISTER_LIST_LIMIT: usize = 4096;

/// Frozen conclusion for the unreadable `CurrentEL` register.
pub const CURRENT_EL_MESSAGE: &str = "CurrentEL is not exposed by this TRACE32/per through either the register window or the \
     SPR access class (architecture MRS encoding S3_0_C4_C2_2 = 0x30422). Read ESR_EL1 / \
     FAR_EL1 / ELR_EL1 / SPSR_EL1, or the CPSR.M field, to determine the exception level.";
