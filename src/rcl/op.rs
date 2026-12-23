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

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, timeout_at};

use crate::config::Protocol;
use crate::error::{ApiFamily, Error, Result};
use crate::model::{
    Address, Breakpoint, BreakpointImpl, BreakpointKind, Register, RegisterWidth, Symbol,
    decode_eval_result, symbol_by_address_request, symbol_name_from_response, symbol_name_request,
    trace_record_bytes,
};
use crate::rcl::status::{TargetState, status_error};
use crate::rcl::{Transport, deadline_after};
use crate::wire::{Reader, Request, RequestFormat, Response, Writer};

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

    /// Checks connectivity with `T32_Ping` (`0x73/0x00`).
    pub async fn ping(&mut self) -> Result<()> {
        let response = self
            .transact(COMMAND_PING, 0x00, Vec::new(), RequestFormat::Compact)
            .await?;
        ensure_success(ApiFamily::Ping, response)?;
        Ok(())
    }

    /// Reads the debugger state with `T32_GetState` (`0x74/0x10`).
    pub async fn target_state(&mut self) -> Result<TargetState> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_GET_STATE,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::State, response)?;
        match response.payload.first() {
            Some(state) => Ok(TargetState(u64::from(*state))),
            None => Err(Error::Api {
                code: 0,
                detail: Some("empty get_state response".to_owned()),
            }),
        }
    }

    /// Executes one PRACTICE command and returns its error text.
    ///
    /// `T32_ExecuteCommand` runs under the client's configured timeout; use
    /// [`Self::execute_with_timeout`] to override it (or to wait without a
    /// deadline).
    pub async fn execute(&mut self, cmd: &str) -> Result<String> {
        self.execute_with_timeout(cmd, Some(self.timeout)).await
    }

    /// Executes one PRACTICE command under an explicit timeout.
    ///
    /// `None` means "no deadline" (a far-future deadline, so the transport
    /// signatures stay unchanged). `Some(Duration::ZERO)` is fire-and-forget:
    /// the command is still transmitted under a short send grace period, but
    /// no response is waited for or required (tool-spec `run_practice_script`
    /// `≤0 → 0 超时，不等待完成`). Status errors use the `Command` family.
    pub async fn execute_with_timeout(
        &mut self,
        cmd: &str,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.execute_family(ApiFamily::Command, cmd, timeout).await
    }

    /// Executes one PRACTICE command with status errors in the `Practice`
    /// family (used for macro declarations, assignments, and CMM scripts).
    pub async fn execute_practice(&mut self, cmd: &str) -> Result<String> {
        self.execute_practice_with_timeout(cmd, Some(self.timeout))
            .await
    }

    /// [`Self::execute_practice`] under an explicit timeout.
    pub async fn execute_practice_with_timeout(
        &mut self,
        cmd: &str,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.execute_family(ApiFamily::Practice, cmd, timeout).await
    }

    /// Evaluates a PRACTICE expression and decodes the typed result.
    ///
    /// Status errors use the `Function` family.
    pub async fn evaluate(&mut self, expr: &str) -> Result<Value> {
        self.evaluate_family(ApiFamily::Function, expr).await
    }

    /// Shared `T32_ExecuteCommand` path with an operation family and timeout.
    async fn execute_family(
        &mut self,
        family: ApiFamily,
        cmd: &str,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let (payload, format) = text_request(cmd);
        let response = self
            .transact_with_timeout(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_COMMAND,
                payload,
                format,
                timeout,
            )
            .await?;
        let response = practice_success(family, response)?;
        Ok(function_result_text(&response.payload).unwrap_or_default())
    }

    /// Shared `T32_ExecuteFunction` path with an operation family.
    async fn evaluate_family(&mut self, family: ApiFamily, expr: &str) -> Result<Value> {
        let (payload, format) = text_request(expr);
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_FUNCTION,
                payload,
                format,
            )
            .await?;
        let response = practice_success(family, response)?;
        decode_function_result(family, &response.payload)
    }

    /// Reads `len` bytes of target memory in [`MAX_PACKET_SIZE`] chunks.
    ///
    /// The access class maps `None`/`D` to the data class (`0`) and `P` to the
    /// program class (`1`); every other class is an invalid argument. A zero
    /// length returns an empty vector without sending a request; a length
    /// above [`MAX_MEMORY_READ_TOTAL`] is rejected before anything is sent
    /// (it would otherwise chunk into tens of thousands of round trips). A
    /// response shorter than the requested chunk is returned as received and
    /// ends the read; extra response bytes beyond the chunk are ignored.
    pub async fn read_memory(&mut self, addr: &Address, len: u32) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        if len > MAX_MEMORY_READ_TOTAL {
            return Err(Error::InvalidArgument(format!(
                "read_memory 'length' above {MAX_MEMORY_READ_TOTAL} bytes is not supported"
            )));
        }
        let access = memory_access(addr)?;
        // Validate the whole requested range before sending any chunk: a
        // range crossing the 32-bit address boundary must fail with no
        // partial request, not after earlier chunks were already exchanged.
        let last_address = addr
            .value
            .checked_add(u64::from(len) - 1)
            .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
        u32_address(addr.value)?;
        u32_address(last_address)?;
        let mut address_value = addr.value;
        let mut remaining = len;
        let mut data = Vec::new();

        while remaining > 0 {
            let chunk = chunk_len(remaining);
            let request_address = u32_address(address_value)?;
            let payload = memory_payload(request_address, access, chunk as u16);
            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_MEMORY_READ,
                    payload,
                    RequestFormat::CompactLen(MEMORY_LENGTH),
                )
                .await?;
            let response = ensure_success(ApiFamily::MemoryRead, response)?;

            let received = response.payload.len().min(chunk as usize);
            data.extend_from_slice(&response.payload[..received]);
            if received < chunk as usize {
                break;
            }

            address_value = address_value
                .checked_add(u64::from(chunk))
                .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
            remaining -= chunk;
        }
        Ok(data)
    }

    /// Writes target memory in [`MAX_PACKET_SIZE`] chunks.
    ///
    /// Every request keeps the fixed length byte `10`; the data follows the
    /// eight fixed bytes and is not counted by that byte. Empty data is a
    /// no-op. A total above [`MAX_MEMORY_READ_TOTAL`] is rejected before
    /// anything is sent, symmetric with [`Self::read_memory`]. The access
    /// class mapping is the same as [`Self::read_memory`].
    pub async fn write_memory(&mut self, addr: &Address, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_MEMORY_READ_TOTAL as usize {
            return Err(Error::InvalidArgument(format!(
                "write_memory 'data' above {MAX_MEMORY_READ_TOTAL} bytes is not supported"
            )));
        }
        let access = memory_access(addr)?;
        // Reject a range crossing the 32-bit address boundary upfront so no
        // earlier chunk is written before the out-of-range tail is noticed.
        let last_address = addr
            .value
            .checked_add(data.len() as u64 - 1)
            .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
        u32_address(addr.value)?;
        u32_address(last_address)?;
        let mut address_value = addr.value;
        let mut offset = 0usize;

        while offset < data.len() {
            let chunk = (data.len() - offset).min(MAX_PACKET_SIZE as usize);
            let request_address = u32_address(address_value)?;
            let mut payload = memory_payload(request_address, access, chunk as u16);
            payload.extend_from_slice(&data[offset..offset + chunk]);

            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_MEMORY_WRITE,
                    payload,
                    RequestFormat::CompactLen(MEMORY_LENGTH),
                )
                .await?;
            ensure_success(ApiFamily::MemoryWrite, response)?;

            address_value = address_value
                .checked_add(chunk as u64)
                .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
            offset += chunk;
        }
        Ok(())
    }

    /// Reads the current trace state of a trace type.
    ///
    /// Sends `0x74/0x82` (`T32_GetTraceState`) with a `[tracetype, 0]`
    /// payload. The response carries `state` as a `u8`, then the record
    /// `total` and the `min`/`max` record numbers as little-endian `u32`
    /// values (official `T32_GetTraceState` response layout).
    pub async fn trace_state(&mut self, tracetype: u8) -> Result<(u8, u32, u32, u32)> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_TRACE_STATE,
                vec![tracetype, 0],
                RequestFormat::CompactLen(TRACE_STATE_LENGTH),
            )
            .await?;
        let response = ensure_success(ApiFamily::State, response)?;

        if response.payload.len() < 16 {
            return Err(Error::Api {
                code: 0,
                detail: Some("short get_trace_state response".to_owned()),
            });
        }
        let state = response.payload[0];
        let size = u32::from_le_bytes(response.payload[4..8].try_into().expect("4 bytes"));
        let min = u32::from_le_bytes(response.payload[8..12].try_into().expect("4 bytes"));
        let max = u32::from_le_bytes(response.payload[12..16].try_into().expect("4 bytes"));
        Ok((state, size, min, max))
    }

    /// Reads trace records of a trace type.
    ///
    /// Sends `0x74/0x83` (`T32_ReadTrace`) requests, each bounded to
    /// [`MAX_PACKET_SIZE`] bytes of record data (`2048 / mask byte count`
    /// records per request), until `count` records are collected. The payload
    /// is `[tracetype, 0, start:u32, mask:u32, count:u16]` with the fixed
    /// length byte 14; the response is the raw record stream, decoded by the
    /// tool layer. A response shorter than the requested chunk means the
    /// trace buffer ran out: the whole records that arrived are kept and the
    /// read stops instead of skipping the missing ones; payload bytes beyond
    /// the requested chunk are dropped, like [`Self::read_memory`] ignores
    /// extra response bytes.
    pub async fn trace_read(
        &mut self,
        tracetype: u8,
        start: u32,
        count: u16,
        mask: u32,
    ) -> Result<Vec<u8>> {
        let record_bytes = trace_record_bytes(mask);
        let per_chunk: u32 = match record_bytes {
            0 => u32::from(count), // nothing to decode; a single request suffices
            bytes => (MAX_PACKET_SIZE / bytes).max(1).min(u32::from(count)),
        };

        let mut remaining = u32::from(count);
        let mut next_start = start;
        let mut records = Vec::new();
        while remaining > 0 {
            let chunk_count = remaining.min(per_chunk);
            let mut payload = Vec::with_capacity(12);
            payload.extend_from_slice(&[tracetype, 0]);
            payload.extend_from_slice(&next_start.to_le_bytes());
            payload.extend_from_slice(&mask.to_le_bytes());
            payload.extend_from_slice(&(chunk_count as u16).to_le_bytes());

            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_TRACE_READ,
                    payload,
                    RequestFormat::CompactLen(TRACE_READ_LENGTH),
                )
                .await?;
            let response = ensure_success(ApiFamily::State, response)?;
            if record_bytes == 0 {
                // mask 0 selects no record fields: there is nothing to
                // decode or advance on (the single request still runs,
                // matching the official API shape).
                records.extend_from_slice(&response.payload);
                remaining -= chunk_count;
                continue;
            }

            let record_bytes = record_bytes as usize;
            let expected = chunk_count as usize * record_bytes;
            if response.payload.len() >= expected {
                records.extend_from_slice(&response.payload[..expected]);
            } else {
                let whole = response.payload.len() / record_bytes * record_bytes;
                records.extend_from_slice(&response.payload[..whole]);
                break;
            }

            // The record number wraps mod 2^32, matching the official
            // `(uint32_t) StartRecord` semantics.
            next_start = next_start.wrapping_add(chunk_count);
            remaining -= chunk_count;
        }
        Ok(records)
    }

    /// Reset the target CPU: `SYStem.UP` plus `Register.RESet`.
    ///
    /// Sends `0x74/0x11` (`T32_ResetCPU`, "Prepare for Emulation") with an
    /// empty payload. This re-establishes control of a crashed target and
    /// brings the emulation up; it is not how a running program is stopped
    /// (`break_` is).
    pub async fn reset_cpu(&mut self) -> Result<()> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_RESET,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        ensure_success(ApiFamily::State, response)?;
        Ok(())
    }

    /// Stop the running PRACTICE state machine.
    ///
    /// Sends `0x72/0x00` (`T32_Stop`) with an empty payload. Useful to break
    /// out of a long-running `run_practice_script`. A stopped script leaves
    /// the target in whatever state it reached; there is no resume. The
    /// official `T32_Stop` returns "0 or 1 for ok", so status 1 is success.
    pub async fn stop_practice(&mut self) -> Result<()> {
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_STOP,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        if response.status > 1 {
            return Err(status_error(ApiFamily::State, &response));
        }
        Ok(())
    }

    /// Query whether the PRACTICE state machine is running.
    ///
    /// Sends `0x72/0x03` (`T32_GetPracticeState`) with an empty payload; the
    /// single response byte is the running flag.
    pub async fn practice_state(&mut self) -> Result<bool> {
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_STATE,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        match ensure_success(ApiFamily::State, response)?.payload.first() {
            Some(0) => Ok(false),
            Some(_) => Ok(true),
            None => Err(Error::Api {
                code: 0,
                detail: Some("empty practice_state response".to_owned()),
            }),
        }
    }

    /// Read the text content of a opened TRACE32 window.
    ///
    /// Sends `0x74/0x70` (`T32_GetWindowContent`) with the requested byte
    /// count, offset, print code (`0x41` ASCII, `0x42` ASCII explicit, `0x43`
    /// ASCII with prompt, `0x44` CSV, `0x45` XML) and a NUL-terminated
    /// window-opening PRACTICE command. The response leads with the actual
    /// byte count (clamped to `requested - 1` by the server); the text is
    /// decoded lossily and truncated to that count. Returns the decoded text
    /// together with the actual (clamped) byte count: the lossy conversion
    /// can change the string's byte length, so callers must report the
    /// server's count, not `text.len()`.
    pub async fn window_content(
        &mut self,
        command: &str,
        requested: u32,
        offset: u32,
        print_code: u32,
    ) -> Result<(String, u32)> {
        // The length byte is part of the Compact envelope; a command that
        // does not fit must be an argument error, not a wrapped length that
        // desynchronizes the protocol.
        let length = u8::try_from(15 + command.len()).map_err(|_| {
            Error::InvalidArgument(format!(
                "window command is too long ({} bytes; the RCL length byte allows at most 240)",
                command.len()
            ))
        })?;
        let mut payload = Vec::with_capacity(12 + command.len() + 1);
        payload.extend_from_slice(&requested.to_le_bytes());
        payload.extend_from_slice(&offset.to_le_bytes());
        payload.extend_from_slice(&print_code.to_le_bytes());
        payload.extend_from_slice(command.as_bytes());
        payload.push(0);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_WINDOW_CONTENT,
                payload,
                RequestFormat::CompactLen(length),
            )
            .await?;
        let response = ensure_success(ApiFamily::State, response)?;

        let actual = if response.payload.len() >= 4 {
            u32::from_le_bytes(response.payload[0..4].try_into().expect("4 bytes"))
        } else {
            0
        };
        // The official `T32_GetWindowContent` clamps the server's count at
        // `requested - 1` when it is `>= requested` (the caller's buffer must
        // keep one byte for the NUL); mirror that so an oversized reply
        // cannot overflow the reported length.
        let actual = if actual >= requested {
            requested.saturating_sub(1)
        } else {
            actual
        };
        // A payload shorter than the count field has no text bytes at all;
        // slicing unconditionally at offset 4 would panic.
        let text_bytes = response.payload.get(4..).unwrap_or(&[]);
        let end = (actual as usize).min(text_bytes.len());
        Ok((
            String::from_utf8_lossy(&text_bytes[..end]).into_owned(),
            actual,
        ))
    }

    /// Execute a Lua script inside TRACE32.
    ///
    /// Sends `0x74/0xB0` (`T32_ExecuteLua`) in the long form: no generic
    /// length field, then `filename_len:u16`, `input_len:u16`,
    /// `output_len:u16`, `mode:u8`, one reserved byte, and the filename
    /// followed directly by the raw input bytes. The reserved byte matches
    /// the official `T32_ExecuteLua` (hremote.c): `mode` is written at
    /// `OUTBUFFER[10]` and the filename starts at `OUTBUFFER[12]`, so byte
    /// 11 travels with the message; the total length is
    /// `12 + filename_len + input_len`. The response is `output_len` bytes
    /// of script output, truncated by the client to what actually arrived.
    /// The `filename` and `input` lengths must fit their `u16` wire fields
    /// (the tool layer enforces far tighter bounds; this guards direct
    /// library use against silent truncation).
    pub async fn lua_execute(
        &mut self,
        filename: &str,
        mode: u8,
        input: &[u8],
        output_size: u16,
    ) -> Result<Vec<u8>> {
        if filename.len() > u16::MAX as usize {
            return Err(Error::InvalidArgument(
                "lua_execute filename exceeds the 65535-byte wire field".to_owned(),
            ));
        }
        if input.len() > u16::MAX as usize {
            return Err(Error::InvalidArgument(
                "lua_execute input exceeds the 65535-byte wire field".to_owned(),
            ));
        }
        let mut payload = Vec::with_capacity(11 + filename.len() + input.len());
        payload.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        payload.extend_from_slice(&(input.len() as u16).to_le_bytes());
        payload.extend_from_slice(&output_size.to_le_bytes());
        payload.push(mode);
        payload.push(0); // reserved byte between mode and filename
        payload.extend_from_slice(filename.as_bytes());
        payload.extend_from_slice(input);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_LUA_EXECUTE,
                payload,
                RequestFormat::Raw,
            )
            .await?;
        if response.status != 0 {
            // The official `T32_ExecuteLua` reads only the status byte on
            // failure (hremote.c: `T32_Errno = INBUFFER[2]`); the payload is
            // script output, not error text, so never render it as detail.
            return Err(Error::from_status(ApiFamily::State, response.status, None));
        }

        let count = response.payload.len().min(usize::from(output_size));
        Ok(response.payload[..count].to_vec())
    }

    /// Reads a register object by name.
    ///
    /// This is [`Self::read_register_on`] without a core selector; the
    /// default core (PowerView's focus) is used.
    pub async fn read_register(&mut self, name: &str) -> Result<Register> {
        self.read_register_on(name, None).await
    }

    /// Reads a register object by name on an optional target core.
    ///
    /// There is no official width lookup, so widths are tried in the order
    /// R64, R32, R128, R256, R512 and the first decodable success wins. If all
    /// five attempts fail, the first error is returned. An optional `core`
    /// is written as the `CO` tag of every request.
    pub async fn read_register_on(&mut self, name: &str, core: Option<u16>) -> Result<Register> {
        checked_register_name(name)?;
        let widths = [
            RegisterWidth::R64,
            RegisterWidth::R32,
            RegisterWidth::R128,
            RegisterWidth::R256,
            RegisterWidth::R512,
        ];
        let mut first_error = None;

        for width in widths {
            let mut writer = Writer::new();
            Register::encode_read(name, width, core, &mut writer)?;
            let payload = writer.into_inner();
            let length = object_length(&payload)?;

            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_REGISTER_READ,
                    payload,
                    RequestFormat::CompactLen(length),
                )
                .await?;
            if response.status != 0 {
                if first_error.is_none() {
                    first_error = Some(status_error(ApiFamily::Register, &response));
                }
                continue;
            }

            match Register::decode(&mut Reader::new(&response.payload)) {
                Ok(register) => return Ok(register),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        Err(first_error
            .unwrap_or_else(|| Error::Register(format!("register '{name}' could not be read"))))
    }

    /// Writes a register object by name.
    ///
    /// This is [`Self::write_register_on`] without a core selector; the
    /// default core (PowerView's focus) is used.
    pub async fn write_register(&mut self, name: &str, value: &[u8]) -> Result<()> {
        self.write_register_on(name, None, value).await
    }

    /// Writes a register object by name on an optional target core.
    ///
    /// The width comes from the value length: 4 bytes = R32, 8 = R64,
    /// 16 = R128, 32 = R256, 64 = R512. The payload is the register parameter
    /// block (including the optional `CO` tag) followed by the raw value
    /// bytes.
    pub async fn write_register_on(
        &mut self,
        name: &str,
        core: Option<u16>,
        value: &[u8],
    ) -> Result<()> {
        let width = match value.len() {
            4 => RegisterWidth::R32,
            8 => RegisterWidth::R64,
            16 => RegisterWidth::R128,
            32 => RegisterWidth::R256,
            64 => RegisterWidth::R512,
            other => {
                return Err(Error::InvalidArgument(format!(
                    "register value must be 4, 8, 16, 32, or 64 bytes, got {other}"
                )));
            }
        };
        checked_register_name(name)?;

        let mut writer = Writer::new();
        Register::encode_read(name, width, core, &mut writer)?;
        writer.bytes(value);
        let payload = writer.into_inner();
        let length = object_length(&payload)?;

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_REGISTER_WRITE,
                payload,
                RequestFormat::CompactLen(length),
            )
            .await?;
        ensure_success(ApiFamily::Register, response)?;
        Ok(())
    }

    /// Writes a breakpoint object (`set` byte `1`).
    pub async fn set_breakpoint(&mut self, bp: &Breakpoint) -> Result<()> {
        self.write_breakpoint_object(1, bp).await
    }

    /// Lists the breakpoints currently configured in TRACE32.
    ///
    /// The response payload is `count:u16` followed by 13-byte records; an
    /// incomplete trailing record is ignored.
    pub async fn list_breakpoints(&mut self) -> Result<Vec<Breakpoint>> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_BREAKPOINT_LIST,
                vec![BREAKPOINT_LIST_FILTER, 0x00],
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::BreakpointRead, response)?;
        Ok(decode_breakpoint_list(&response.payload))
    }

    /// Deletes the breakpoint at `addr` (`set` byte `0`), carrying the
    /// breakpoint's own kind: the delete object must match the type of the
    /// breakpoint that was created, or TRACE32 leaves data breakpoints
    /// (READ/WRITE/RW) in place while a PROGRAM-typed delete reports success.
    pub async fn delete_breakpoint(&mut self, addr: &Address, kind: BreakpointKind) -> Result<()> {
        let bp = Breakpoint {
            address: addr.clone(),
            kind,
            imp: BreakpointImpl::Auto,
            size: None,
            action: 0,
            enabled: true,
            core: None,
        };
        self.write_breakpoint_object(0, &bp).await
    }

    /// Queries a symbol object by name (`0x74/0x68`).
    ///
    /// An empty response, or one that decodes to no name and no other tags,
    /// means the symbol was not found.
    pub async fn symbol_by_name(&mut self, name: &str) -> Result<Option<Symbol>> {
        checked_padded_length(name)?;
        let block = symbol_name_request(name)?;
        let message_size = block
            .len()
            .checked_add(6)
            .and_then(|size| u16::try_from(size).ok())
            .ok_or_else(|| symbol_message_too_long(block.len()))?;

        let mut payload = Vec::with_capacity(2 + block.len());
        payload.extend_from_slice(&message_size.to_le_bytes());
        payload.extend_from_slice(&block);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_SYMBOL_QUERY,
                payload,
                RequestFormat::CompactLen(SYMBOL_QUERY_LENGTH),
            )
            .await?;
        let response = ensure_success(ApiFamily::Symbol, response)?;
        if response.payload.is_empty() {
            return Ok(None);
        }

        let symbol = Symbol::decode(&mut Reader::new(&response.payload))?;
        let empty = symbol.name.is_empty()
            && symbol.address.is_none()
            && symbol.size.is_none()
            && symbol.path.is_none();
        Ok(if empty { None } else { Some(symbol) })
    }

    /// Queries the symbol name at an address (`0x74/0x67`).
    ///
    /// An empty name means the address is not a symbol start, so the result
    /// is `None`; otherwise the symbol carries the requested address.
    pub async fn symbol_by_address(&mut self, addr: &Address) -> Result<Option<Symbol>> {
        let payload = symbol_by_address_request(u32_address(addr.value)?, 256);
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_SYMBOL_BY_ADDRESS,
                payload,
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::Symbol, response)?;

        let name = symbol_name_from_response(&response.payload);
        Ok(if name.is_empty() {
            None
        } else {
            Some(Symbol {
                name,
                address: Some(addr.clone()),
                size: None,
                path: None,
            })
        })
    }

    /// Translates a logical/linear address to physical, or vice versa
    /// (`0x74/0x37`).
    ///
    /// `translation` selects the direction: `0x1` physical, `0x2` logical,
    /// `0x3` linear (official `T32_AddrTranslatePhysical` style constants).
    /// The payload is the fixed `[id][msgsize][translation]` header followed
    /// by the A64 address block; `msgsize` is the total message length, like
    /// the `msgsize` field of `symbol_by_name`.
    pub async fn address_translate(
        &mut self,
        address: &Address,
        translation: u16,
    ) -> Result<Address> {
        let block = {
            let mut writer = Writer::new();
            address.encode(0, &mut writer)?;
            writer.into_inner()
        };
        let message_size = u16::try_from(ADDRESS_QUERY_FIXED + block.len())
            .map_err(|_| Error::InvalidArgument("address translate block too large".to_owned()))?;

        let mut payload = Vec::with_capacity(6 + block.len());
        payload.extend_from_slice(&ADDRESS_QUERY_ID.to_le_bytes());
        payload.extend_from_slice(&message_size.to_le_bytes());
        payload.extend_from_slice(&translation.to_le_bytes());
        payload.extend_from_slice(&block);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_ADDRESS_QUERY,
                payload,
                RequestFormat::CompactLen(2),
            )
            .await?;
        // `0x5A` (FN1) is the official "address translation failed" status;
        // `Error::Api.code` is a `u8`, so the official constant 0x10b0 is
        // kept in the detail text only.
        if response.status == T32_FN1 {
            return Err(Error::Api {
                code: T32_FN1,
                detail: Some("MMU translation failed".to_owned()),
            });
        }
        let response = ensure_success(ApiFamily::State, response)?;
        Address::decode(&mut Reader::new(&response.payload))
    }

    /// Reads a variable through `Var.VALUE(<name>)` (`0x72/0x05`).
    ///
    /// Status errors use the `Variable` family rather than `Function`.
    pub async fn read_variable(&mut self, name: &str) -> Result<Value> {
        let expression = format!("Var.VALUE({name})");
        let (payload, format) = text_request(&expression);
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_FUNCTION,
                payload,
                format,
            )
            .await?;
        let response = practice_success(ApiFamily::Variable, response)?;
        decode_function_result(ApiFamily::Variable, &response.payload)
    }

    /// Writes a variable through `Var.Assign <name>=<value>` (`0x72/0x04`).
    ///
    /// Status errors use the `Variable` family rather than `Command`.
    pub async fn write_variable(&mut self, name: &str, value: &str) -> Result<()> {
        let command = format!("Var.Assign {name}={value}");
        let (payload, format) = text_request(&command);
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_COMMAND,
                payload,
                format,
            )
            .await?;
        practice_success(ApiFamily::Variable, response)?;
        Ok(())
    }

    /// Reads the most recent TRACE32 message line and its type (`0x76/0x00`).
    ///
    /// The payload starts with a four-byte little-endian message type stored
    /// as a `uint16_t` by the official `T32_GetMessage`, followed by the text
    /// up to the first NUL. Payloads shorter than four bytes carry no type
    /// (kind `0`) and their text starts at offset 0.
    pub async fn message(&mut self) -> Result<RemoteMessage> {
        let response = self
            .transact(
                COMMAND_GET_MESSAGE,
                0x00,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::GetMessage, response)?;
        Ok(decode_message(&response.payload))
    }

    /// Reads the most recent TRACE32 message text (`0x76/0x00`).
    ///
    /// This is [`Self::message`] with the type code discarded.
    pub async fn last_message(&mut self) -> Result<String> {
        Ok(self.message().await?.text)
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

    /// Sends a breakpoint object with the given `set` flag.
    async fn write_breakpoint_object(&mut self, set: u8, bp: &Breakpoint) -> Result<()> {
        let mut writer = Writer::new();
        bp.encode(&mut writer)?;
        let block = writer.into_inner();

        let mut payload = Vec::with_capacity(2 + block.len());
        payload.push(set);
        payload.push(0x00);
        payload.extend_from_slice(&block);
        let length = object_length(&payload)?;

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_BREAKPOINT_WRITE,
                payload,
                RequestFormat::CompactLen(length),
            )
            .await?;
        ensure_success(ApiFamily::BreakpointWrite, response)?;
        Ok(())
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

/// Returns the response on success, or the structured PRACTICE error.
///
/// `0x72/0x04` and `0x72/0x05` responses keep their layout on failure
/// (`docs/protocol-spec.md` §3.3 and §3.3.1): the text length is the `u32` at
/// payload offset 4 and the text starts at payload offset 8. Those offsets are
/// relative to the RCL payload, i.e. they are `T32_INBUFFER[8]` and
/// `T32_INBUFFER[12]` in the official C API.
fn practice_success(family: ApiFamily, response: Response) -> Result<Response> {
    if response.status == 0 {
        Ok(response)
    } else {
        Err(practice_status_error(family, &response))
    }
}

/// Builds the typed error for a failed `0x04`/`0x05` response.
///
/// The detail is the lossy UTF-8, trimmed text field at payload offset 8, with
/// its length taken from payload offset 4 and clamped to the available bytes.
/// An empty or too-short field falls back to [`status_error`] so the mapping's
/// default text is still produced.
fn practice_status_error(family: ApiFamily, response: &Response) -> Error {
    let payload = &response.payload;
    if payload.len() >= 8 {
        let length = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
        let available = payload.len() - 8;
        let end = 8 + length.min(available);
        let text = String::from_utf8_lossy(&payload[8..end]).trim().to_owned();
        if !text.is_empty() {
            return Error::from_status(family, response.status, Some(text));
        }
    }
    status_error(family, response)
}

/// Converts a memory address into the 32-bit field used by `0x74/0x30`/`31`.
fn u32_address(value: u64) -> Result<u32> {
    u32::try_from(value).map_err(|_| {
        Error::InvalidArgument(format!(
            "address 0x{value:x} does not fit in the 32-bit Remote API address field"
        ))
    })
}

/// Maps [`Address::access`] to the `T32_ReadMemory`/`T32_WriteMemory` class.
fn memory_access(address: &Address) -> Result<u8> {
    match address.access.as_deref() {
        None | Some("D") => Ok(0),
        Some("P") => Ok(1),
        Some(other) => Err(Error::InvalidArgument(format!(
            "unsupported memory access class '{other}' (expected D or P)"
        ))),
    }
}

/// Builds the eight fixed bytes of a memory request.
fn memory_payload(address: u32, access: u8, size: u16) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&address.to_le_bytes());
    payload.push(access);
    payload.push(0x00);
    payload.extend_from_slice(&size.to_le_bytes());
    payload
}

/// The compact `len` byte counts command, option, `BufferSize`, text, and NUL:
/// `2 + 4 + text.len() + 1` (`docs/protocol-spec.md` §2.1 and §3.3). Text uses
/// the compact envelope while that value fits its `u8` field.
const COMPACT_TEXT_MAX: usize = 255 - 6 - 1;

/// Builds the payload and wire form shared by `execute` and `evaluate`.
///
/// The payload is `BufferSize:u32 = 2048 | text | NUL`. The compact envelope
/// is used while its length byte fits ([`COMPACT_TEXT_MAX`]); longer text uses
/// `Long16`.
fn text_request(text: &str) -> (Vec<u8>, RequestFormat) {
    let mut payload = Vec::with_capacity(5 + text.len());
    payload.extend_from_slice(&MAX_PACKET_SIZE.to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload.push(0);

    let format = if text.len() <= COMPACT_TEXT_MAX {
        RequestFormat::Compact
    } else {
        RequestFormat::Long16
    };
    (payload, format)
}

/// Extracts `(result_type, text)` from an `ExecuteFunction` response.
///
/// Per `docs/protocol-spec.md` §3.3.1, `payload[0..4]` is the result type,
/// `payload[4..8]` the text length, and the text starts at payload offset 8.
/// `None` means fewer than eight fixed bytes were present.
fn function_result(payload: &[u8]) -> Option<(u32, String)> {
    if payload.len() < 8 {
        return None;
    }
    let result_type = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let result_size = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
    let available = payload.len() - 8;
    let length = result_size.min(available);
    Some((
        result_type,
        String::from_utf8_lossy(&payload[8..8 + length]).into_owned(),
    ))
}

/// Returns the result text of an `ExecuteCommand` response, or an empty
/// string when the response is too short to carry it.
fn function_result_text(payload: &[u8]) -> Option<String> {
    function_result(payload).map(|(_, text)| text)
}

/// Decodes an `ExecuteFunction` payload through [`decode_eval_result`].
fn decode_function_result(family: ApiFamily, payload: &[u8]) -> Result<Value> {
    let (result_type, text) =
        function_result(payload).ok_or_else(|| truncated_function_response(family))?;
    Ok(decode_eval_result(result_type, &text))
}

/// Builds the malformed-response error for the operation family.
fn truncated_function_response(family: ApiFamily) -> Error {
    let message = "truncated function response".to_owned();
    match family {
        ApiFamily::Variable => Error::Variable(message),
        ApiFamily::Practice => Error::Practice(message),
        ApiFamily::Command => Error::Command(message),
        _ => Error::Function(message),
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

/// Ensures a `NM` name field (length plus NUL, padded to even) fits the
/// object codec's `u16` length.
fn checked_padded_length(name: &str) -> Result<usize> {
    let unpadded = name
        .len()
        .checked_add(1)
        .ok_or_else(|| name_too_long(name.len()))?;
    let padded = unpadded
        .checked_add(unpadded % 2)
        .ok_or_else(|| name_too_long(name.len()))?;
    if padded > usize::from(u16::MAX) {
        return Err(name_too_long(name.len()));
    }
    Ok(padded)
}

/// The official `T32_MAX_REGNAME` limit for register names (t32.h: 15).
const T32_MAX_REGNAME: usize = 15;

/// Validates a register name against the official `T32_MAX_REGNAME` bound.
///
/// The official C API rejects longer names up front (`strlen > 15` →
/// `T32_COM_PARA_FAIL`); mirror that so the wire stays within the register
/// object's name buffer.
fn checked_register_name(name: &str) -> Result<()> {
    if name.len() > T32_MAX_REGNAME {
        return Err(Error::InvalidArgument(format!(
            "register name is too long ({} bytes; the official limit is {T32_MAX_REGNAME})",
            name.len()
        )));
    }
    Ok(())
}

fn name_too_long(length: usize) -> Error {
    Error::InvalidArgument(format!(
        "name is too long for the RCL object encoding ({length} bytes; the name field is 16-bit)"
    ))
}

fn symbol_message_too_long(length: usize) -> Error {
    Error::InvalidArgument(format!(
        "symbol query message is too long ({length} bytes; the msgsize field is 16-bit)"
    ))
}

/// Decodes the `count:u16` + 13-byte-record breakpoint list payload.
fn decode_breakpoint_list(payload: &[u8]) -> Vec<Breakpoint> {
    if payload.len() < 2 {
        return Vec::new();
    }
    let count = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    let available = (payload.len() - 2) / BREAKPOINT_RECORD_LEN;
    let mut breakpoints = Vec::with_capacity(count.min(available));

    let mut offset = 2;
    for _ in 0..count {
        if payload.len() - offset < BREAKPOINT_RECORD_LEN {
            break;
        }
        let record = &payload[offset..offset + BREAKPOINT_RECORD_LEN];
        let address = u64::from(u32::from_le_bytes([
            record[0], record[1], record[2], record[3],
        ]));
        let enabled = record[4] & 0x01 != 0;
        let kind_code = u32::from_le_bytes([record[5], record[6], record[7], record[8]]);
        let aux_code = u32::from_le_bytes([record[9], record[10], record[11], record[12]]);

        breakpoints.push(Breakpoint {
            address: Address {
                access: None,
                machine: None,
                space: None,
                value: address,
            },
            kind: breakpoint_kind(kind_code),
            imp: breakpoint_impl(aux_code),
            size: None,
            action: 0,
            enabled,
            core: None,
        });
        offset += BREAKPOINT_RECORD_LEN;
    }
    breakpoints
}

/// Maps a breakpoint-list type code; unknown codes degrade to `Program`.
fn breakpoint_kind(code: u32) -> BreakpointKind {
    match code {
        0x02 => BreakpointKind::Read,
        0x04 => BreakpointKind::Write,
        0x06 => BreakpointKind::ReadWrite,
        _ => BreakpointKind::Program,
    }
}

/// Maps a breakpoint-list auxiliary code to the implementation; unknown codes
/// degrade to `Auto`.
fn breakpoint_impl(code: u32) -> BreakpointImpl {
    match code {
        0x01 => BreakpointImpl::Soft,
        0x02 => BreakpointImpl::OnChip,
        0x04 => BreakpointImpl::Hard,
        0x08 => BreakpointImpl::Mark,
        _ => BreakpointImpl::Auto,
    }
}

/// Extracts the type and text of a `T32_GetMessage` response.
///
/// Per the official `T32_GetMessage` (`hremote.c`), the response payload holds
/// a four-byte little-endian `uint32_t` message type at offset 0 and the
/// NUL-terminated message text at offset 4. The C API copies the type into a
/// `uint16_t`, so the value is truncated to its low 16 bits. A payload
/// shorter than four bytes has no type field (`kind = 0`), and its text
/// starts at offset 0.
fn decode_message(payload: &[u8]) -> RemoteMessage {
    let (kind, text) = if payload.len() >= 4 {
        let raw = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        (raw as u16, &payload[4..])
    } else {
        (0, payload)
    };
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    RemoteMessage {
        kind,
        text: String::from_utf8_lossy(&text[..end]).into_owned(),
    }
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
