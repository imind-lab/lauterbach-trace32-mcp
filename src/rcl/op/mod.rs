// SPDX-License-Identifier: Apache-2.0

//! Typed RCL operations: [`RclClient`] builds one [`Request`] per operation,
//! sends it through [`Transport`], and decodes the response.
//!
//! The client owns the transport, the connect timeout, and a one-byte request
//! id. Ids start at `1`, increment for every request, and wrap from `255` to
//! `1` without ever using `0` ([`next_id`]). Each operation runs under one
//! deadline that covers both the send and the matching response.
//!
//! Wire conventions follow `docs/protocol-spec.md`:
//!
//! * memory reads/writes (`0x74/0x30`, `0x74/0x31`) use the fixed length byte
//!   `10` and split at [`MAX_PACKET_SIZE`] (2048) bytes;
//! * `execute`/`evaluate` (`0x72/0x04`, `0x72/0x05`) carry a `BufferSize:u32`
//!   plus NUL-terminated text and switch to `Long16` when the compact length
//!   no longer fits;
//! * object subcommands (register, breakpoint, symbol) carry a
//!   command-specific first length byte through
//!   [`RequestFormat::CompactLen`].
//!
//! A nonzero response status is converted through [`status_error`] with the
//! operation family, so `90..=93` resolve to the expected typed error.

mod breakpoint;
mod lua;
mod memory;
mod practice;
mod register;
mod session;
mod symbol;
mod trace;
mod translate;
mod variable;
mod window;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::time::{Instant, timeout_at};

use crate::config::Protocol;
use crate::error::{ApiFamily, Error, Result};
use crate::rcl::status::status_error;
use crate::rcl::{Transport, deadline_after};
use crate::wire::{Request, RequestFormat, Response};

/// Official `MAXPACKETSIZE`: the largest memory transfer per request.
pub const MAX_PACKET_SIZE: u32 = 2048;

/// Largest total memory transfer accepted in one call (`16 MiB`), for both
/// `read_memory` and `write_memory`; larger requests are rejected before a
/// single byte is sent, since they would otherwise chunk into tens of
/// thousands of round trips.
pub const MAX_MEMORY_READ_TOTAL: u32 = 16 * 1024 * 1024;

/// Send grace period for a zero-timeout (fire-and-forget) request: the
/// command is still transmitted under this short deadline, only the
/// response wait is skipped.
const FIRE_AND_FORGET_SEND_GRACE: Duration = Duration::from_secs(2);

/// `RAPI_CMD_DEVICE_SPECIFIC`.
const COMMAND_DEVICE: u8 = 0x74;
/// `RAPI_CMD_PING`.
const COMMAND_PING: u8 = 0x73;
/// `RAPI_CMD_EXECUTE_PRACTICE`.
const COMMAND_EXECUTE_PRACTICE: u8 = 0x72;
/// `RAPI_CMD_GETMSG`.
const COMMAND_GET_MESSAGE: u8 = 0x76;
/// `RAPI_CMD_ATTACH`.
const COMMAND_ATTACH: u8 = 0x71;

/// `T32_DEV_ICE` — the "Debugger" device channel (`"B::"`) that unlocks all
/// API functions. The implicit default (`T32_DEV_OS`, `"::"`) disables every
/// device-specific command (`0x74` family).
const ATTACH_DEVICE_ICE: u8 = 0x01;

/// `RAPI_DSCMD_GETSTATE`.
const OPTION_GET_STATE: u8 = 0x10;
/// `RAPI_DSCMD_RESET` ("Prepare for Emulation").
const OPTION_RESET: u8 = 0x11;
/// `RAPI_DSCMD_REGISTER_OBJ_READ`.
const OPTION_REGISTER_READ: u8 = 0x25;
/// `RAPI_DSCMD_REGISTER_OBJ_WRITE`.
const OPTION_REGISTER_WRITE: u8 = 0x26;
/// `RAPI_DSCMD_MEMORY_READ`.
const OPTION_MEMORY_READ: u8 = 0x30;
/// `RAPI_DSCMD_MEMORY_WRITE`.
const OPTION_MEMORY_WRITE: u8 = 0x31;
/// `RAPI_DSCMD_BREAKPOINT_OBJ_WRITE`.
const OPTION_BREAKPOINT_WRITE: u8 = 0x45;
/// `RAPI_DSCMD_BREAKPOINT_LIST`.
const OPTION_BREAKPOINT_LIST: u8 = 0x64;
/// `RAPI_DSCMD_SYMBOL_GETBYADDRESS`.
const OPTION_SYMBOL_BY_ADDRESS: u8 = 0x67;
/// `RAPI_DSCMD_SYMBOL_QUERYOBJ`.
const OPTION_SYMBOL_QUERY: u8 = 0x68;
/// `RAPI_DSCMD_TRACE_STATE` (64-bit variant).
const OPTION_TRACE_STATE: u8 = 0x82;
/// `RAPI_DSCMD_TRACE_READ`.
const OPTION_TRACE_READ: u8 = 0x83;
/// `RAPI_DSCMD_WINDOW_CONTENT`.
const OPTION_WINDOW_CONTENT: u8 = 0x70;
/// `RAPI_DSCMD_LUA_EXECUTE`.
const OPTION_LUA_EXECUTE: u8 = 0xB0;
/// `RAPI_DSCMD_ADDRESS_OBJ_QUERY`: `T32_AddressTranslate` / `T32_AddressTranslate64`.
const OPTION_ADDRESS_QUERY: u8 = 0x37;

/// `T32_ExecuteCommand`: execute PRACTICE text and return error text.
const PRACTICE_EXECUTE_COMMAND: u8 = 0x04;
/// `T32_ExecuteFunction`: evaluate an expression and return typed text.
const PRACTICE_EXECUTE_FUNCTION: u8 = 0x05;
/// `T32_Stop`: stop the running PRACTICE state machine.
const PRACTICE_STOP: u8 = 0x00;
/// `T32_GetPracticeState`: query whether the PRACTICE state machine is running.
const PRACTICE_STATE: u8 = 0x03;

/// Fixed length byte of `T32_ReadMemory`/`T32_WriteMemory`: command, option,
/// and the eight fixed address/access/size bytes; trailing write data is not
/// counted.
const MEMORY_LENGTH: u8 = 10;

/// Length byte of `T32_GetTraceState`: command, option, and the two fixed
/// trace-type/reserved bytes.
const TRACE_STATE_LENGTH: u8 = 4;

/// Length byte of `T32_ReadTrace`: command, option, and the ten fixed
/// trace-type/start/mask bytes; the trailing count field is not counted.
const TRACE_READ_LENGTH: u8 = 14;

/// Official `T32_ReadTrace` record-data chunk bound (`LINE_SBLOCK`): the
/// largest number of record bytes returned per request. Distinct from
/// [`MAX_PACKET_SIZE`] (the 2048-byte memory-transfer bound).
pub const TRACE_READ_BLOCK: u32 = 4096;

/// Length byte of a symbol-object query; the real size is in the `msgsize`
/// field at payload offset 0.
const SYMBOL_QUERY_LENGTH: u8 = 2;

/// Query id of an address translation request; only one request is in
/// flight at a time, so the official client uses a constant.
const ADDRESS_QUERY_ID: u16 = 0;

/// Fixed header of an address translation: `[id][msgsize][translation]`
/// precedes the A64 address block.
const ADDRESS_QUERY_FIXED: usize = 10;

/// `T32_FN1`: MMU translation of the address failed.
const T32_FN1: u8 = 0x5A;

/// Size of one breakpoint-list record: `addr:u32`, flags:u8, `type:u32`,
/// `auxtype:u32`.
const BREAKPOINT_RECORD_LEN: usize = 13;

/// `misc` selector of the breakpoint list request.
const BREAKPOINT_LIST_FILTER: u8 = 0x77;

/// The next request id: starts at `1` from `0` and wraps `255` to `1`.
pub fn next_id(current: u8) -> u8 {
    match current {
        0 | 255 => 1,
        other => other + 1,
    }
}

/// Per-process session identity for [`RclClient`] sessions.
///
/// Every [`RclClient::connect`] stamps a monotonically increasing id from
/// this counter, so two clients are never the same session even when one
/// replaces the other in an instance slot. The id is advisory only:
/// cancellation cleanup compares it against the client still in the slot and
/// does nothing on a mismatch (it never errors or logs on a mismatch).
static SESSION_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_session_id() -> u64 {
    SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// Number of bytes to transfer in the next memory request.
pub fn chunk_len(remaining: u32) -> u32 {
    remaining.min(MAX_PACKET_SIZE)
}

/// One decoded `T32_GetMessage` response.
///
/// `kind` is the message type the official C API stores in a `uint16_t`, so
/// the 32-bit wire value is truncated to its low 16 bits. `text` is the
/// lossy-UTF-8 prefix before the first NUL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMessage {
    pub kind: u16,
    pub text: String,
}

/// A connected typed RCL client.
#[derive(Debug)]
pub struct RclClient {
    transport: Transport,
    timeout: Duration,
    /// Per-process session identity stamped by [`Self::connect`] (see
    /// [`next_session_id`]); lets slot-holding callers detect that the slot
    /// was replaced by a different session.
    session_id: u64,
    /// Request id of the most recent operation; `0` before the first one.
    id: u8,
    /// Session-stable `FPU(name)`/`VPU(name)` probe outcomes (see
    /// [`Self::unit_probe`]); a redial starts empty.
    unit_probes: HashMap<String, (bool, bool)>,
    /// Cached AArch64 ISA probe outcome (`None` = not probed yet); the
    /// target's ISA cannot change during a session, and a redial starts
    /// fresh.
    aarch64: Option<bool>,
}

impl RclClient {
    /// Opens a transport (including its handshake), attaches to the debugger
    /// device channel, and returns a client.
    ///
    /// The attach (`T32_Attach(T32_DEV_ICE)`, `0x71/0x01`) follows the
    /// transport handshake immediately: without it the session stays on the
    /// default `"::"` basic-OS channel, where every device-specific command
    /// (`0x74` family) is disabled and never answered (protocol-spec §1.1
    /// step 4; live-verified on TRACE32 R.2023.02). The attach consumes
    /// request id 1; the counter then resets, so application traffic still
    /// starts at id 1 — RCL ids are correlation tokens, and the official
    /// clients reuse them too (wrap at 255).
    pub async fn connect(
        host: &str,
        port: u16,
        protocol: Protocol,
        timeout: Duration,
    ) -> Result<Self> {
        let transport = Transport::open(host, port, protocol, timeout).await?;
        let mut client = Self {
            transport,
            timeout,
            session_id: next_session_id(),
            id: 0,
            unit_probes: HashMap::new(),
            aarch64: None,
        };
        let response = client
            .transact(
                COMMAND_ATTACH,
                ATTACH_DEVICE_ICE,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        if response.status != 0 {
            return Err(Error::Connection(format!(
                "T32_Attach(T32_DEV_ICE) failed with status {}",
                response.status
            )));
        }
        client.id = 0;
        Ok(client)
    }

    /// Whether a connection-level failure closed the underlying transport.
    ///
    /// The client remains in its instance slot (a later `connect` replaces
    /// it), but it can no longer serve requests; session-state reporting
    /// must treat it as disconnected.
    pub fn is_closed(&self) -> bool {
        self.transport.is_closed()
    }

    /// The per-process session identity of this connection.
    ///
    /// Unique per [`Self::connect`]; comparison lets callers verify that the
    /// client they captured is still the one in a slot (advisory only).
    pub(crate) fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Cached `FPU(name)`/`VPU(name)` probe outcome for this session.
    ///
    /// The register-unit classification is a property of the connected
    /// target, so it stays valid for the connection's lifetime; a redial
    /// starts fresh. The cache keeps repeated `read_all_registers`/
    /// `snapshot` calls from spending two evaluates per register on the
    /// probes again.
    pub fn unit_probe(&self, name: &str) -> Option<(bool, bool)> {
        self.unit_probes.get(name).copied()
    }

    /// Remember the `FPU(name)`/`VPU(name)` probe outcome for this session.
    pub fn remember_unit_probe(&mut self, name: &str, outcome: (bool, bool)) {
        self.unit_probes.insert(name.to_owned(), outcome);
    }

    /// Cached AArch64 ISA probe outcome for this session (`None` = not
    /// probed yet).
    pub fn aarch64_probe(&self) -> Option<bool> {
        self.aarch64
    }

    /// Remember the AArch64 ISA probe outcome for this session.
    pub fn remember_aarch64(&mut self, value: bool) {
        self.aarch64 = Some(value);
    }

    /// Closes the transport. Calling it more than once is a no-op.
    pub async fn disconnect(&mut self) -> Result<()> {
        self.transport.close().await;
        Ok(())
    }

    /// Sends one request and waits for the response with the same id.
    async fn transact(
        &mut self,
        command: u8,
        option: u8,
        payload: Vec<u8>,
        format: RequestFormat,
    ) -> Result<Response> {
        self.transact_with_timeout(command, option, payload, format, Some(self.timeout))
            .await
    }

    /// Sends one request and waits for the response under an explicit timeout.
    ///
    /// `None` uses a far-future deadline instead of changing the transport
    /// signatures; unrepresentable spans (for example `Duration::MAX`) saturate
    /// to the same far-future deadline rather than panicking.
    ///
    /// `Some(Duration::ZERO)` is fire-and-forget (tool-spec
    /// `run_practice_script`): the request is transmitted under a short send
    /// grace period and a synthesized success response is returned without
    /// waiting for the real one. The unread response is drained as a stale id
    /// by the next operation.
    async fn transact_with_timeout(
        &mut self,
        command: u8,
        option: u8,
        payload: Vec<u8>,
        format: RequestFormat,
        timeout: Option<Duration>,
    ) -> Result<Response> {
        let id = next_id(self.id);
        self.id = id;
        let request = Request {
            command,
            option,
            id,
            payload,
        };
        let fire_and_forget = timeout == Some(Duration::ZERO);
        let deadline = if fire_and_forget {
            // A zero deadline must still transmit the command; only the
            // response wait is skipped.
            Instant::now() + FIRE_AND_FORGET_SEND_GRACE
        } else {
            deadline_after(timeout)
        };

        // If the caller's future is cancelled while the send is in flight,
        // the partial TCP frame (or partial UDP fragment sequence) must not
        // be mistaken for a usable stream. The guard marks the transport
        // closed on drop unless the send completed normally.
        struct SendCancelGuard<'a> {
            transport: &'a mut Transport,
            completed: bool,
        }
        impl Drop for SendCancelGuard<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    self.transport.mark_closed();
                }
            }
        }

        let sent = {
            let mut guard = SendCancelGuard {
                transport: &mut self.transport,
                completed: false,
            };
            let result =
                timeout_at(deadline, guard.transport.send_request_as(&request, format)).await;
            guard.completed = true;
            result
        };
        match sent {
            Err(_) => {
                // A send cut short by the deadline may have left a partial
                // TCP frame (or a partial UDP message) on the wire, so the
                // stream can no longer be trusted. Closing it lets the
                // client reconnect instead of mistaking the stream for a
                // healthy one.
                self.transport.close().await;
                return Err(send_phase_timeout_error(id));
            }
            Ok(Err(error)) => return Err(error),
            Ok(Ok(())) => {}
        }
        if fire_and_forget {
            // No response is waited for or required; the real response (if
            // any) is discarded by its id on the next operation.
            return Ok(Response {
                status: 0,
                id,
                payload: Vec::new(),
            });
        }
        self.transport.recv_response(id, deadline).await
    }
}

/// Returns the response on success, or the family-mapped error otherwise.
fn ensure_success(family: ApiFamily, response: Response) -> Result<Response> {
    if response.status == 0 {
        Ok(response)
    } else {
        Err(status_error(family, &response))
    }
}

/// The first length byte of an object request is the whole message size
/// (`4 + payload.len()`) and must fit in one byte.
fn object_length(payload: &[u8]) -> Result<u8> {
    let total = payload
        .len()
        .checked_add(4)
        .ok_or_else(|| Error::InvalidArgument("RCL object message length overflow".to_owned()))?;
    u8::try_from(total).map_err(|_| {
        Error::InvalidArgument(format!(
            "RCL object message is too long for its 8-bit length field ({total} bytes)"
        ))
    })
}

/// The error returned when the send phase of an operation exceeds its
/// deadline.
///
/// The interrupted write may have left a partial frame on the wire, so the
/// transport is closed alongside this error; the message names the reset so
/// the caller never mistakes the stream for a healthy one.
fn send_phase_timeout_error(id: u8) -> Error {
    Error::Timeout(format!(
        "sending RCL message id {id} timed out; the connection was reset"
    ))
}

#[cfg(test)]
mod tests {
    use super::send_phase_timeout_error;

    #[test]
    fn send_phase_timeout_error_names_the_id_and_the_reset() {
        let error = send_phase_timeout_error(7);
        let text = error.to_string();
        assert!(text.contains("message id 7"), "{text}");
        assert!(text.contains("connection was reset"), "{text}");
        assert_eq!(error.category(), "TimeoutError");
    }
}
