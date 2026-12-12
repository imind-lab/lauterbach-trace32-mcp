// SPDX-License-Identifier: Apache-2.0

//! Target-state-neutral model types.
//!
//! These types encode the wire and text representations that the tool layer
//! shares with TRACE32: [`Address`] for the `[access:][machine:::][space::]`
//! value grammar and its A32/A64 object block, [`Register`]/[`RegisterWidth`]
//! for register objects and their read-by-name parameter blocks, the AArch64
//! alias and SPR table ([`normalize_register_name`], [`spr_address`],
//! [`spr_entry`]),
//! [`Breakpoint`]/[`BreakpointKind`]/[`BreakpointImpl`] for breakpoint blocks
//! and their frozen display text, [`Symbol`] and its query request/response
//! helpers, the variable and PRACTICE-macro object codecs, and
//! [`decode_eval_result`] for turning `T32_ExecuteFunction` result text into
//! JSON. None depends on an active debugger session.

pub mod aarch64;
pub mod address;
pub mod breakpoint;
pub mod practice;
pub mod register;
pub mod script_header;
pub mod symbol;
pub mod tracerecord;
pub mod variable;

pub use aarch64::{SPR_NAMES, normalize_register_name, spr_address, spr_entry};
pub use address::Address;
pub use breakpoint::{Breakpoint, BreakpointImpl, BreakpointKind};
pub use practice::decode_eval_result;
pub use register::{Register, RegisterWidth};
pub use symbol::{
    Symbol, symbol_by_address_request, symbol_name_from_response, symbol_name_request,
};
pub use tracerecord::{TraceRecord, decode_trace_records, trace_record_bytes, trace_state_name};
pub use variable::{macro_decode, macro_request, variable_decode, variable_request};
