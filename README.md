# lauterbach-trace32-mcp

This repository contains an independent, unofficial Rust implementation of an
MCP server for the Lauterbach TRACE32 debugger. MCP — the
[Model Context Protocol](https://modelcontextprotocol.io) — lets AI assistants
call the server's 62 tools and read its MCP resources. The server speaks the
TRACE32 Remote API (RCL) directly, so no extra language runtime is involved.

With an active TRACE32 session, an assistant can set breakpoints, inspect
registers and memory, step through code, evaluate expressions, run PRACTICE
scripts, and browse peripheral registers without leaving the conversation.

---

## Features

**The server exposes 62 tools:**

| Area | Tools |
|---|---|
| Connection and state | `connect`, `disconnect`, `ping`, `get_state`, `get_message`, `manage_instances` (list/connect/disconnect instances by port) |
| Execution control | Run/halt/reset: `go`, `break_`, `reset_cpu`. Stepping: `step`, `step_asm`, `step_hll`, `step_over`. Return: `go_up`, `go_return` |
| PRACTICE commands | `run_command`, `evaluate_function`, `run_practice_script`, `stop_practice_script`, `get_practice_state` |
| Skill scripts | `run_skill_script` (runs `scripts/*.cmm` from a configured skill directory; header-gated under `strict`) |
| Memory access | `read_memory`, `read_memory_typed`, `write_memory_typed` |
| Register access | `read_register`, `read_all_registers`, `write_register` |
| Breakpoint management | `set_breakpoint`, `list_breakpoints`, `delete_breakpoint` |
| Source variables | `read_variable`, `write_variable` |
| Symbol lookup | `query_symbol_by_name`, `query_symbol_by_address` |
| Global macros | `get_practice_macro`, `set_practice_macro` |
| Composite / high-level | Context and source: `snapshot`, `get_context`, `get_source_location`, `evaluate_expression`. Stack and code: `backtrace`, `disassemble`, `set_breakpoint_at_symbol`, `run_until`. Symbols and search: `list_functions`, `list_global_variables`, `search_memory`. Memory and system: `read_string`, `dump_memory_formatted`, `write_memory`, `get_system_info` |
| Official manuals | `list_trace32_docs`, `search_trace32_docs` |
| Peripheral descriptions | `list_per_files`, `load_per_file`, `per_read_register` |
| Trace analysis | `get_trace_state`, `read_trace` |
| Window content | `get_window_content` |
| SNOOPer diagnosis | `snoop_pc` (samples the program counter through the SNOOPer workflow and parses `SNOOPer.List`, for targets that ignore `break_`) |
| Lua scripting | `run_lua_script` (requires a TRACE32 build with integrated Lua) |
| Address translation | `address_translate` |

**Available resources:**

- `trace32://docs/<filename>` — a PDF manual from the TRACE32 `pdf/` directory,
  with cached `pdftotext` text extraction.
- `trace32://skills` — the catalog of skills discovered under the configured
  skill roots, with each skill's available scripts.
- `trace32://skills/<name>` — the `SKILL.md` document of one configured skill.
- `trace32://hints` — debugging notes supplied by the user, also appended to
  the server instructions at startup.

**Transport options.** The default transport is stdio. `--bind IP:PORT` serves
the same 62 tools over MCP Streamable HTTP at the fixed `/mcp` endpoint, with
an optional Bearer token and an Origin allowlist (see
[HTTP transport](#http-transport)).

**Multiple instances (AMP).** One server can address several TRACE32 PowerView
instances on the same host. Extra Remote API ports are declared with
`--instance` / `T32_INSTANCES`; every tool then accepts an optional `instance`
argument that selects the target port for that call, and non-default instances
connect lazily on first use. `manage_instances` lists instance state and opens
or closes sessions explicitly (see
[Multiple instances](#multiple-instances-amp)).

**Structured failures.** Every failed tool call returns an `isError` result
whose text is `{error, message, suggestion}` JSON. Suggestions are derived from
the typed error and, when the TRACE32 message matches a known pattern, from
that message (for example `wrong parameter type`, `unknown command`, a bus
error, or an AArch64 system-register lookup). API status codes with official
semantics get dedicated advice: code 4 (`T32_ERR_STD_RESET`) points at system
bring-up, code 16 (`T32_ERR_STD_BUSERROR`) explains that the address is likely
unmapped while the connection itself is fine, and register FN2/status 91
reports that the requested `core` exceeds the target's core count.

**LLM-oriented instructions.** The server instructions explain target states,
address access classes, when debug symbols are required, which composite tools
to prefer, and how errors are shaped. When skill roots are configured they also
explain how to discover and run skill scripts; when extra instance ports are
configured they also list those ports and explain per-call `instance` selection
and `manage_instances`.

**Non-blocking startup.** The MCP client is served immediately. A background
task tries to reach TRACE32 every 5 seconds; if the debugger is unavailable the
server stays up and the `connect` tool can open a session later.

**Defensive behavior.** Breakpoint deletion is verified instead of trusting
TRACE32's success reply, AArch64 system registers fall back to the SPR access
class (switching the core focus around the access when `core` is given),
`run_until` halts an already-running target first, and common TRACE32
failures produce actionable suggestions.

---

## Prerequisites

- **Rust 1.100 or newer** (the crate uses edition 2024 and `rust-version =
  "1.100"`).
- Lauterbach TRACE32 with the Remote API enabled.
- Optional: `pdftotext` from Poppler for documentation text extraction. Without
  it, PDF resources return an error explaining how to install it.

The RCL protocol is implemented in Rust, so no Python, C, or other runtime is
required next to the binary.

### Enable the TRACE32 Remote API

Add these lines to the TRACE32 startup configuration (`config.t32` or the
equivalent file used by your installation):

```
RCL=NETASSIST
PACKLEN=1024
PORT=20000
```

Restart TRACE32 afterwards.

---

## Build and install

```bash
# Debug build
cargo build

# Optimized release build
cargo build --release

# Optional: install the executable into ~/.cargo/bin
cargo install --path .
```

The release binary is `target/release/lauterbach-trace32-mcp` (with `.exe` on
Windows). The rest of this document refers to it as `lauterbach-trace32-mcp`.

---

## Releases / changelog

Release history is tracked in [CHANGELOG.md](CHANGELOG.md). Versioning rules,
platform-named release assets, and the tag-driven release workflow are documented
in [docs/releasing.md](docs/releasing.md).

---

## Usage

### Run the server

```bash
# Defaults: localhost, TCP port 20000
lauterbach-trace32-mcp

# Explicit endpoint
lauterbach-trace32-mcp --host 192.168.1.100 --port 20000

# TRACE32 installation directory and user hints
lauterbach-trace32-mcp --t32-dir ~/t32 --hints ~/.trace32-hints.md

# Verbose logging; repeat the flag for more detail
lauterbach-trace32-mcp -v
lauterbach-trace32-mcp -vv
```

It can also be launched through Cargo:

```bash
cargo run --release -- --host localhost --port 20000
```

Diagnostics go to **stderr**; stdout carries only the MCP JSON-RPC stream.

### Multiple instances (AMP)

One server can address several TRACE32 PowerView instances on the same host,
each with its own Remote API port. Declare the extra ports at startup; the
default port (`--port`, otherwise `20000`) is always included, extra ports are
deduplicated and the default port never repeats:

```bash
# stdio server with three instances: 20000 (default), 20001 and 20002
lauterbach-trace32-mcp --port 20000 --instance 20001 --instance 20002

# same set through the environment (comma-separated)
T32_INSTANCES=20001,20002 lauterbach-trace32-mcp
```

Each value must be an integer in 1–65535; anything else is a startup error
naming `--instance` or `T32_INSTANCES`. Command-line values replace the
environment variable entirely. Omitting `--instance`/`T32_INSTANCES` keeps the
single-instance behavior unchanged.

Every tool except `manage_instances` accepts an optional `instance` argument
that selects the target port for that call. For example, `get_state` with
`{"instance": 20001}`, or `read_memory` with
`{"instance": 20002, "address": "D:0x20000000", "length": 16}`. Omitting
`instance` uses the configured default port. Invalid values (`0`, negative or
above 65535, non-integers such as `1.5`, strings, explicit `null`) fail with a
`ValueError` before any Remote API request is sent.

The default instance still connects in the background at startup, and an
unconnected default instance still reports `RuntimeError (not connected)`.
Non-default instances connect lazily on their first tool call; a failed first
connection is reported exactly like `connect`. `get_system_info` reports the
selected target as `instance.name` = `default` or `instance-<port>`.

`manage_instances` manages sessions across the registry. Its `port` argument
defaults to the configured port and is only meaningful for `connect` and
`disconnect`; `list` ignores it:

```json
{"action": "list"}
{"action": "connect", "port": 20001}
{"action": "disconnect", "port": 20001}
```

`list` returns `{"default_port": <port>, "instances": [{"port", "configured",
"connected"}, ...]}` in ascending port order without opening connections.
`connect` returns `{"port": <port>, "connected": true}` (reusing an existing
session) and `disconnect` returns `{"port": <port>, "connected": false}` even
when nothing was open.

### HTTP transport

Passing `--bind IP:PORT` switches the server from stdio to the MCP Streamable
HTTP transport on the fixed `/mcp` endpoint:

```bash
# Loopback deployment; a token is optional on loopback
lauterbach-trace32-mcp --bind 127.0.0.1:8000
```

A non-loopback bind is refused at startup unless a non-empty Bearer token and
at least one allowed Origin are configured:

```bash
lauterbach-trace32-mcp --bind 0.0.0.0:8000 \
  --token "change-me" \
  --allow-origin https://app.example
```

`--token` and `--allow-origin` only apply to the HTTP transport; supplying
either without `--bind` is a startup error, so a misplaced security option
cannot be silently ignored.

Every request must send `Authorization: Bearer <token>` when a token is
configured; a missing or wrong token is answered with `401 Unauthorized` and
`WWW-Authenticate: Bearer` before any MCP processing. The token never appears
in logs or error messages. Leading and trailing whitespace is trimmed from the
configured token; a value that trims to empty is treated as absent (a CLI
`--token` that trims to empty still counts as supplied, so it fails the
HTTP-only startup gate instead of silently running stdio with no token).

Origin validation is always enabled. A request that carries an `Origin` header
must match one of the `--allow-origin` values. With no allowlist configured,
every request carrying an `Origin` header is refused with `403 Forbidden`;
requests without an `Origin` header (command-line MCP clients) pass. This
mirrors the official t32mcp behavior of rejecting browser-originated requests
by default.

Each `--allow-origin` value is a full origin with a scheme and host, for
example `https://app.example` or `http://localhost:3000`; an entry without a
scheme (such as `app.example`) never matches and is rejected at startup with a
configuration error (rmcp would silently drop it, so it could never protect
anything). An entry without a port
currently matches that scheme and host on any port (rmcp 3.12 semantics, with
a deprecation warning), so include the port when only one is intended.

The allowlist is a request-admission check, not CORS support: the server sends
no CORS headers and does not answer preflight `OPTIONS` requests. A browser
page served from a different origin therefore cannot call the endpoint, even
when its origin is allowlisted; browser clients work only same-origin (for
example through a proxy that also serves the page).

When the bind address is a concrete IP (loopback included), the `Host` header
must be the bind IP, `localhost`, `127.0.0.1`, or `::1`. Binding an unspecified
address (`0.0.0.0`/`::`) disables `Host` validation because the public host
name is deployment-specific; the Bearer token and Origin allowlist then carry
the security boundary.

All HTTP sessions share the same instance registry and per-port TRACE32 RCL
connection slots, so one debugger session per selected instance serves every
client.

The server does not implement TLS. For network deployments, terminate TLS in a
reverse proxy (for example nginx or Caddy) that forwards to a loopback bind
(optionally requiring the token and Origin there as well), and point the MCP
client at `https://<proxy-host>/mcp`. With a concrete loopback bind, a proxy
that forwards the browser's original `Host` header (Caddy's default, or Apache
with `ProxyPreserveHost On`) is refused with `403 Forbidden: Host header is
not allowed` (visible at `-v`). Either make the proxy rewrite the upstream
`Host` — Caddy: `header_up Host {upstream_hostport}`; nginx already defaults
to `$proxy_host` — or bind `0.0.0.0` behind a firewall, which disables `Host`
validation.

### CLI options

| Option | Short | Environment variable | Default | Purpose |
|---|---|---|---|---|
| `--host` | `-H` | `T32_HOST` | `localhost` | TRACE32 host name or IP address |
| `--protocol` | | `T32_PROTOCOL` | `TCP` | Transport selection (`TCP`/`UDP`) |
| `--port` | `-p` | `T32_PORT` | `20000` | Port exposed by the Remote API |
| `--instance` | | `T32_INSTANCES` | none | Additional TRACE32 instance ports (repeatable; comma-separated in the environment; see [Multiple instances](#multiple-instances-amp)) |
| `--timeout` | | `T32_TIMEOUT` | `60.0` | Connect timeout, in seconds |
| `--t32-dir` | | `T32SYS` | `~/t32` | TRACE32 installation root (holds `pdf/` and `*.per`; usually `C:\T32` on Windows) |
| `--hints` | | `T32_HINTS` | none | Hints file or directory (see [User hints](#user-hints)) |
| `--skills` | | `T32_SKILLS` | none | Skill root directories (repeatable; see [Skills](#skills)) |
| `--cache-dir` | | `T32_CACHE_DIR` | `~/.cache/lauterbach-trace32-mcp` | Directory for cached PDF text |
| `--bind` | | `T32_BIND` | none | Bind address (`IP:PORT`) for MCP Streamable HTTP; omit for stdio |
| `--token` | | `T32_TOKEN` | none | Bearer token required on every HTTP request (whitespace-trimmed) |
| `--allow-origin` | | `T32_ALLOW_ORIGINS` | none | Origin admitted by the HTTP Origin check (not CORS; repeatable; comma-separated in the environment) |
| `--verbose` | `-v` | | off | Verbosity; repeat the flag for more detail |

Command-line values take precedence over environment variables, which take
precedence over defaults. Environment values are whitespace-trimmed; a
whitespace-only value counts as unset. The `connect` tool can override host, port, protocol,
and timeout for one call; every tool can select a configured instance with the
`instance` argument.

---

## Client configuration

### Claude Code

```bash
claude mcp add --transport stdio lauterbach-trace32 \
  --env T32_HOST=localhost \
  --env T32_PORT=20000 \
  --env T32SYS=~/t32 \
  --env T32_HINTS=/path/to/hints \
  -- /absolute/path/to/lauterbach-trace32-mcp
```

Or, without installing, through Cargo:

```bash
claude mcp add --transport stdio lauterbach-trace32 \
  --env T32_HOST=localhost \
  --env T32_PORT=20000 \
  -- cargo run --release --manifest-path /path/to/lauterbach-trace32-mcp/Cargo.toml
```

### Claude Desktop

On macOS the configuration file is
`~/Library/Application Support/Claude/claude_desktop_config.json`; on Windows it
is `%APPDATA%\Claude\claude_desktop_config.json`.
```json
{
  "mcpServers": {
    "lauterbach-trace32": {
      "command": "/absolute/path/to/lauterbach-trace32-mcp",
      "env": {
        "T32_HOST": "localhost",
        "T32_PORT": "20000",
        "T32_PROTOCOL": "TCP",
        "T32SYS": "~/t32",
        "T32_HINTS": "/path/to/hints"
      }
    }
  }
}
```

### VS Code / Cursor / Windsurf

Add this to `.vscode/mcp.json` (either workspace or user scope):

```json
{
  "servers": {
    "lauterbach-trace32": {
      "type": "stdio",
      "command": "/absolute/path/to/lauterbach-trace32-mcp",
      "env": {
        "T32_HOST": "localhost",
        "T32_PORT": "20000",
        "T32SYS": "~/t32",
        "T32_HINTS": "/path/to/hints"
      }
    }
  }
}
```

### OpenAI Agents SDK

Any stdio-capable MCP client can launch the server; only the command differs:

```python
from agents import Agent, MCPServerStdio
import asyncio

async def main():
    async with MCPServerStdio(
        command="/absolute/path/to/lauterbach-trace32-mcp",
        env={"T32_HOST": "localhost", "T32_PORT": "20000"},
    ) as server:
        agent = Agent(name="debugger", mcp_servers=[server])
        # The agent can now call the TRACE32 tools.

asyncio.run(main())
```

---

## Tool reference

Tools return either one JSON text block or, for commands with no data result,
a short confirmation text. Execution-related tools also report the current PC
and, when symbols are loaded, the function and source location.

### Connection

#### `connect`

Open a Remote API session, replacing the selected instance's session only
after the new connection succeeds.

| Parameter | Type | Default | Description |
|---|---|---|---|
| `node` | string | configured host | Host name or IP |
| `port` | integer | configured port | Remote API port |
| `protocol` | `TCP`\|`UDP` | configured protocol | Transport |
| `timeout` | number | configured timeout | Connect timeout; clamped to 0.1–3600 seconds |
| `instance` | integer | configured port | Instance port to store the session in (`1`–`65535`; see [Multiple instances](#multiple-instances-amp)) |

Invalid or missing `node`/`port`/`protocol`/`timeout` values fall back to the
server configuration instead of failing the call. When both `instance` and
`port` are given and differ, the call fails with a `ValueError`; when `instance`
is omitted, a non-default `port` also selects the instance slot.

#### `disconnect`

Close the selected instance's session. Returns
`"Disconnected from TRACE32 debugger."`, or `"No active connection."` when
nothing was open; both are success results. The optional `instance` argument
selects the instance (default: the configured port).

#### `manage_instances`

List, connect, or disconnect TRACE32 instances by Remote API port.

| Parameter | Type | Default | Description |
|---|---|---|---|
| `action` | `list`\|`connect`\|`disconnect` | required | Operation to perform |
| `port` | integer | configured port | Instance port for `connect`/`disconnect`; `list` ignores it |

`list` returns `default_port` and the known `instances` (`port`, `configured`,
`connected`) in ascending port order without connecting anything. `connect`
returns `{"port", "connected": true}` and reuses an existing session;
`disconnect` returns `{"port", "connected": false}` even when no session was
open. An unknown `action` or an out-of-range `port` is a `ValueError`.

#### `ping`

Probe the debugger and return `"Ping successful — debugger is reachable."`.

#### `get_state`

Return `{state, state_name}`:

| Code | Name | Meaning |
|---|---|---|
| 0 | `down` | Target switched off / not running |
| 1 | `bootstall` | Boot stall (x86 only) |
| 2 | `stopped` | Target stopped |
| 3 | `running` | Executing |

Other codes are returned as `state_<n>`.

#### `get_message`

Return `{text, type}` for the most recent TRACE32 message-line entry. If the
text mentions `breakpoint configuration invalid`, a `note` explains that the
breakpoint cannot be armed at that address/core and that retrying other
breakpoint implementations will not help.

---

### Execution control

| Tool | Behavior |
|---|---|
| `go` | Resume execution; returns `{action: "go", status: "running"}` |
| `break_` | Halt the target |
| `step` | Step according to the current HLL/assembly mode |
| `step_asm` | Step one assembly instruction |
| `step_hll` | Step one high-level source line |
| `step_over` | Step over the current call |
| `go_up` | Run until the current function returns |
| `go_return` | Return immediately from the current function |

Except for `go`, these tools return `action`, `status`, `pc`, `function`,
`source_file`, and `source_line`; symbol-derived fields are `null` when they
cannot be resolved. `go_return` retries as `Go.Up` when TRACE32 cannot find a
return point (no return points, too many return points, or not inside a
function); the result then carries `"fallback": "go_up"` and an explanatory
`note`.

`break_` sends `Break` with a bounded retry (3 attempts, 100 ms apart) when
TRACE32 rejects the halt with a "target running" error — a live-observed
transient rejection. Other errors surface immediately. When the rejection
persists (a wedged core, e.g. after a session left the target running on a
degraded debug link), the error is rewritten into a halt-specific envelope
whose suggestion points at recovery (retry, check `get_state`, power-cycle or
re-run the bring-up script) instead of the contradictory "call break_ first".

---

### PRACTICE commands and scripts

#### `run_command`

Execute a PRACTICE command exactly as supplied:

```
run_command("SYStem.Up")
run_command("Data.dump 0x20000000")
run_command("Register.Set PC 0x0")
run_command("Symbol.SYmbol", device_prompt="B::")
```

`device_prompt` prepends an optional device prompt prefix (such as `B::` or
`::`) to the wire text. Only non-empty strings of ASCII letters, digits, and
`::` pairs are accepted, up to 10 characters; anything else is rejected before
a request is sent.

#### `evaluate_function`

Run a PRACTICE function expression; the result is `{function, result}`:

```
evaluate_function("STATE.RUN()")
evaluate_function("Register(PC)")
evaluate_function("Var.VALUE(myVar)")
```

PRACTICE arguments are type-classed: a bare `0x...` literal is an INTEGER, so
address-class parameters need `P:0x...`, `D:0x...`, or a symbol name.
`ADDRESS()` is not a PRACTICE function.

On AArch64, `Register(NAME)` for a system register such as `ESR_EL1` retries
through the SPR access class; the response then adds `spr` and a `note`.
`Register(FP)` is retried as `Register(X29)` and reports `alias_of`.

#### `run_practice_script`

Run a CMM script and wait for it to finish. A script that aborts mid-way is
reported as an error (`script aborted: <error lines>`), never as success —
T32 answers the `DO` request itself with success, so the tool scans the
message area (bounded by a unique sentinel line) for error-type lines after
the run.

| Argument | Type | Required? | Description |
|---|---|---|---|
| `script_path` | string | yes | Path of the CMM script, optionally followed by arguments (`C:/init.cmm arg1`) |
| `timeout` | number | no | Wait limit in seconds. Missing or non-numeric values default to a 300 s cap (the tool holds the shared connection, so an unbounded default would block every other tool); `<= 0` sends the `DO` without waiting (fire-and-forget, no completion check) |

Line endings: TRACE32 aborts LF-only script files with misleading errors
(live-verified on R.2023.02 — a Linux-authored board script never even loaded
its ELF because the macro assignments mis-parsed). The tool detects bare `\n`
and transparently runs a CRLF-normalized copy; scripts with CRLF endings run
unchanged.

#### `run_skill_script`

Run `scripts/<script_name>.cmm` from a configured skill and wait for it to
finish, with the same completion and abort handling as `run_practice_script`.

| Argument | Type | Required? | Description |
|---|---|---|---|
| `skill_name` | string | yes | Skill directory name (`[A-Za-z0-9_-]`) |
| `script_name` | string | yes | Script file stem under `<skill>/scripts` (`[A-Za-z0-9_-]`) |
| `script_args` | object | no | Declared script arguments appended to the `DO` line |
| `timeout` | number | no | Same wait semantics as `run_practice_script` |

Success is `Script completed: <skill>/<script>`. Under the `strict` execution
policy the script must declare `; {"strict": true}` in its header; a script
that does not is refused before any request reaches TRACE32. Skill roots are
described under [Skills](#skills).

---

### Memory

#### `read_memory`

Return raw bytes as `hex` plus `ascii`, with the echoed `address` and the
actual `length`.

| Parameter | Type | Description |
|---|---|---|
| `length` | integer | How many bytes to return |
| `address` | string | Target address, e.g. `D:0x1000` |

`length` is the number of bytes actually returned, which can be smaller than
the requested count.

#### `read_memory_typed`

Read one typed scalar and return `{address, type, value}`.

| Parameter | Type | Description |
|---|---|---|
| `type` | string | One of `int8`, `uint8`, `int16`, `uint16`, `int32`, `uint32`, `int64`, `uint64`, `float`, `double` |
| `byteorder` | string | `little` (default) or `big` |
| `address` | string | Target address |

A short target read is zero-padded to the type width before decoding.

#### `write_memory_typed`

Encode and store one scalar; returns `{address, status, type, value}`. Integer
values are range-checked for the selected type, and non-integer values are
rejected rather than truncated.

---

### Registers

#### `read_register`

Read one register and return an object with `name`, `unit` (`CPU`, `FPU`,
`VPU`, or `SPR`), and either `value` (integer) or `fvalue` (float). `core` is
echoed when supplied.

| Parameter | Type | Description |
|---|---|---|
| `core` | integer | Optional core number |
| `name` | string | Register such as `PC`, `SP`, `LR`, or `R0` |

On AArch64, a failed read triggers the fallbacks:

- `FP` is read as `X29` and the result includes `alias_of: "X29"`.
- Known system registers (`ESR_EL1`, `FAR_EL1`, `SCTLR_EL1`, `VBAR_EL1`,
  `TTBR0_EL1`, `TCR_EL1`, `MAIR_EL1`, EL2/EL3 variants, and EL0 counters) are
  read with `d.l(spr:0x...)` or `d.q(spr:0x...)`; the result includes `spr`,
  `width`, and a `note`.
- `CurrentEL` returns a specific explanation because neither access path
  exposes it.
- Other unknown names keep the original `Register not found` error.

Cross-core behavior (live-verified on a dual-core Cortex-A53): window
registers honor `core` directly through the register object. SPR reads follow
PowerView's core focus, so an explicit `core` temporarily switches the focus
with `CORE <n>.` and restores the previous focus afterwards (verified with
`MPIDR_EL1`, which reads `0x80000000` on core 0 and `0x80000001` on core 1).
A `core` id beyond the target's core count (e.g. `2` on a dual-core target)
fails with a core-range error naming the valid ids.

#### `read_all_registers`

Enumerate registers through `Register.LIST` and return an array of register
objects. Optional `core` and `unit` (`CPU`, `FPU`, `VPU`) arguments filter the
result.

#### `write_register`

Write a register and return the resulting register object.

| Parameter | Type | Description |
|---|---|---|
| `name` | string | Register name, e.g. `PC`, `R0` |
| `value` | integer or number | Integer for CPU/VPU/SPR; number for FPU |
| `core` | integer | Optional core number |

Writes wider than 64 bits are rejected. `core` is honored for window registers
and, for the SPR fallback, through the same temporary focus switch as
`read_register`; a core id beyond the target's core count fails with a
core-range error.

---

### Breakpoints

#### `set_breakpoint`

| Parameter | Type | Default | Description |
|---|---|---|---|
| `impl` | string | `AUTO` (default) | `AUTO` `SOFT` `ONCHIP` `HARD` `MARK` |
| `type` | string | `PROGRAM` (default) | `PROGRAM` `READ` `WRITE` `RW` |
| `address` | string | — | Breakpoint address, e.g. `0x08000100` |
| `size` | integer | — | Size of the breakpoint in bytes |
| `core` | integer | — | Core number |
| `enabled` | boolean | `true` | Enable or disable it |

The result contains the encoded breakpoint text plus best-effort `function`,
`source_file`, and `source_line` fields.

#### `list_breakpoints`

Return an array; each item contains the breakpoint description and the symbol
location resolved at its address.

#### `delete_breakpoint`

Delete the breakpoint at `address`. The handler lists breakpoints first and
reports an error if none matches, then deletes and re-reads the list; a
breakpoint that is still present is reported as a failure. If the initial list
fails, the delete proceeds unverified.

---

### Variables

#### `read_variable`

Read one source-level scalar variable and return `{name, value}`. Debug symbols
must be loaded and the target halted.

```
read_variable("myGlobalVar")
read_variable("myModule\\myStaticVar")
read_variable("flags[0]")
```

This tool reads a single value. For arrays or memory ranges, use
`read_memory` or `dump_memory_formatted`.

#### `write_variable`

Write one scalar variable and return the normalized `{name, value}`. Numeric
strings are converted to integers or finite floats before assignment; strings
that do not parse are passed through as text. Arrays and structs are not
supported.

---

### Symbols

#### `query_symbol_by_name`

Resolve a function, variable, or label by name. The result is
`{address, name, path, size}`; a missing symbol is a `SymbolError`.

#### `query_symbol_by_address`

Resolve the symbol that starts at an address and return
`{address, name, path, size}`; `path` and `size` are null for this query. An
empty `name` means the address is not a symbol start, not that the lookup
failed; the result then includes a `client_note` explaining how to identify the
containing function.

---

### PRACTICE macros

Both tools take the macro name without the leading `&` and return
`{name, value}`. Names may only contain letters, digits, and `_` (the name is
embedded in generated PRACTICE source, so this also guards against script
injection); anything else is rejected with `ValueError`.

#### `get_practice_macro`

Read a global PRACTICE macro. On R.2023.02 the single-line Remote API command
channel never substitutes macro references (live-verified), so the tool runs a
small generated reader script (`PRINT "mcp-macro=&<name>"`) and reads the
value from the message line. An undefined macro is an error
(`macro <name> is not defined`), not an empty value.

#### `set_practice_macro`

Assign a string to a global PRACTICE macro. Embedded
double quotes are escaped by doubling them.

---

### Composite / high-level tools

These tools combine several debugger operations in one call. Most degrade
gracefully: a failed sub-operation becomes `null` or an empty collection
instead of failing the whole call.

#### `get_context`

Return `state`, `state_name`, `pc`, `function`, `source_file`, `source_line`,
`sp`, `lr`, and `cpu`. Registers are always read from TRACE32's **current core
focus**; a `core` argument has no effect here (use `evaluate_function` with
`"CORE()"` to check which core is in focus, or `read_register` with `core` for
a core-specific value).

#### `get_source_location`

Resolve `function`, `source_file`, and `source_line` for an address, defaulting
to the current PC. Returns `address` plus the location fields.

#### `evaluate_expression`

Evaluate a C/C++ expression with `Var.VALUE()` or `Var.STRing()` and return
`expression`, `value`, `type`, and, for `format="hex"`, `hex`.

| Parameter | Type | Default | Description |
|---|---|---|---|
| `expression` | string | — | e.g. `myVar`, `myStruct.field` |
| `format` | string | `decimal` | `decimal`, `hex`, or `string` |

If evaluation fails, `value` is `null` and the result also carries an `error`
field with the underlying TRACE32 failure.

#### `get_system_info`

Return a structured system status: `{cpu, cpu_family, big_endian, instance,
core, state, state_name, state_line}` plus `registers` when
`include_registers=true`. Every queried field is null when its query fails;
`instance` reports the **selected** instance's host, port and protocol, with
`name` = `default` for the configured port and `instance-<port>` otherwise.

#### `read_string`

Read a NUL-terminated C string with `Data.STRing` and return
`{address, string, length}`. Optional `max_length` (default 256) limits the
number of characters kept; `length` is the resulting byte count.

#### `dump_memory_formatted`

Return `{address, length, dump}` where `dump` is a 16-bytes-per-row hex and
ASCII rendering. Optional `length` defaults to 256.

#### `write_memory`

Write hexadecimal bytes and return `{address, length, data_written}`.

| Parameter | Type | Description |
|---|---|---|
| `address` | string | Target address |
| `data` | string | Hex string, e.g. `DEADBEEF` |

#### `backtrace`

Walk up to `depth` frames (default 20) and return
`{frames, depth, truncated}`. Each frame has `frame`, `address`, `function`,
`source_file`, and `source_line`. The original frame position is restored after
the walk.

#### `disassemble`

Read raw instruction bytes and return `{start_address, cpu, instructions,
count, note}`. Each instruction block contains `address` and `hex`. Optional
`address` defaults to the current PC and `count` defaults to 10 instructions of
4 bytes each.

PRACTICE exposes no disassembly-text function through the Remote API, so this
tool returns bytes plus the CPU name rather than decoded mnemonics. If PC
cannot be read, the address falls back to `0x0` and the result includes
`pc_fallback: true` and a `warning`.

#### `set_breakpoint_at_symbol`

Set a typed breakpoint at a function/label name or an address literal.

| Parameter | Type | Default | Description |
|---|---|---|---|
| `symbol` | string | — | Symbol name such as `main`, or an address literal |
| `impl` | string | `AUTO` (default) | `AUTO` `SOFT` `ONCHIP` `HARD` `MARK` |
| `type` | string | `PROGRAM` (default) | `PROGRAM` `READ` `WRITE` `RW` |

The symbol is resolved before the breakpoint is created; an unresolvable symbol
fails instead of leaving a fake breakpoint.

#### `run_until`

Run to an address or symbol using `Go.direct`, which lets TRACE32 manage the
temporary breakpoint. Blocks until halted or until the timeout (default 10
seconds) expires. If TRACE32 says the target is already running, the handler
sends `Break` and retries once.

A timeout is a normal result: it includes `reached: false`,
`status: "timeout"`, the current PC/function/source location when the target
could be halted, and a note about whether execution appears to have reached the
target. The follow-up halt on timeout retries `Break` up to three times (100 ms
apart), so a transiently rejected halt does not leave the target running.

#### `snapshot`

Capture `context`, `backtrace`, `breakpoints`, and `system_info` in one call.
Optional `include_registers` (default false) adds a `registers` array. A failed
section becomes null.

#### `list_functions`

Count symbols matching a wildcard filter with `sYmbol.COUNT()`. Optional
`filter` (default `*`) and `limit` (default 100; accepted for schema
compatibility but unused because no items are returned). The result is
`{count, filter, items, note}`.

`items` is always empty because PRACTICE has no indexed symbol iterator, and
`count` includes every symbol type matching the filter — functions, variables,
and labels alike. Use `query_symbol_by_name` for individual lookups.

#### `list_global_variables`

Same behavior as `list_functions`, with the note phrased for global variables;
set `filter` to a variable pattern such as `g_*`.

#### `search_memory`

Search a range for a hexadecimal byte pattern and return
`{found, address, pattern, search_range}`.

| Parameter | Type | Description |
|---|---|---|
| `start_address` | string | Start of the range |
| `end_address` | string | End of the range (exclusive) |
| `pattern` | string | Hex bytes, e.g. `DEADBEEF` |

Memory is read in chunks, carrying the tail of each chunk into the next read so
patterns that straddle a chunk boundary are still found.

---

### TRACE32 documentation tools

Both tools read the installation's `pdf/` directory. Like every other
non-connection tool they first check for an active session, even though they do
not use the wire protocol.

#### `list_trace32_docs`

Return `{docs, total}`. Each entry has `name`, `category`, `size_kb`,
`pdf_path`, and, when a cached extraction exists, `txt_path`. The category is
the filename prefix before the first `_`, or `other` when the name has no
underscore. Optional `category` filters by case-insensitive prefix.

#### `search_trace32_docs`

Search extracted PDF text (not filenames) for a case-insensitive substring and
return `{results, query, total}`. Each matching document includes its metadata
and up to five text snippets. Documents whose text cannot be extracted are
skipped. An empty query reports every extractable document with an empty
snippet list.

| Parameter | Type | Required | Description |
|---|---|---|---|
| `query` | string | yes | Search keyword |

---

### Peripheral register tools

#### `list_per_files`

Recursively list `.per` files under the TRACE32 installation and return
`{files, total}`. Each entry has `name`, `path`, `size_kb`, and `title`; the
current contract reports `title` as an empty string. Optional `filter` matches
a case-insensitive substring of the filename.

#### `load_per_file`

Resolve a path (`~` is expanded; relative paths are joined to the TRACE32
installation directory) and run `PER.Program`. Returns `{loaded: true, file}`,
or the successful result `{loaded: false, error}` when the file does not exist.

#### `per_read_register`

Read a peripheral register and return `{address, access_width, value, hex}`.

| Parameter | Type | Default | Description |
|---|---|---|---|
| `access_width` | string | `long` | Reads 1 byte (`byte`), 2 bytes (`word`), or 4 bytes (`long`) |
| `address` | string | — | Peripheral register address |

The value is assembled from the raw little-endian bytes. This tool does not
decode PER bitfields; use TRACE32's PowerView/PER view for field-level
inspection.

---

## MCP resource endpoints

### PDF manuals (`trace32://docs/<filename>`)

Every document in `<t32-dir>/pdf` whose name passes the reader's own validation
(non-empty, no `/`, `\`, or `:`, ending in `.pdf` — including a file named
exactly `.pdf`, and in-directory symlinks that resolve inside `pdf/`) is
exposed as a resource, so the listing advertises exactly what reading serves.
Reading one
extracts text with `pdftotext` (blocking work runs on a dedicated thread) and
caches it under `<cache-dir>/<stem>.txt` together with a `<stem>.md5` checksum
sidecar. The cache is reused only while the checksum still matches the PDF;
writes are atomic. Resource names are validated and canonicalized so a request
cannot escape the `pdf/` directory.

### User hints

Resource URI: `trace32://hints`. Hints are configured with `--hints` or
`T32_HINTS`:

- a **file** contributes its contents verbatim;
- a **directory** contributes the file `AGENTS.md` inside it (an unreadable
  path is reported when the resource is read; a missing `AGENTS.md` yields
  empty text).

At startup the server appends the hints to its instructions text, so the model
sees them immediately; the resource re-reads the configured path on every
request, which makes mid-session edits visible.

#### Example hints file

```markdown
# My TRACE32 Debugging Tips

## I2C bring-up
Check the pull-up configuration first and use PER.view with the I2C
peripheral file to verify SCL/SDA pin muxing.

## Flash programming workflow
1. Run SYStem.Up to connect
2. Create the flash algorithm with FLASH.Create ...
3. Program with FLASH.Program ALL /Erase
4. Verify with Data.LOAD.ELF <file> /ComPare
```

Point the server at a hints file or a directory containing `AGENTS.md`:

```bash
lauterbach-trace32-mcp --hints ~/.trace32-hints.md
lauterbach-trace32-mcp --hints ~/.trace32-hints/   # uses ~/.trace32-hints/AGENTS.md
```

### Skills

Skill roots are configured with `--skills DIR` (repeatable) or `T32_SKILLS`
(a platform path list). A skill is a directory whose name uses only ASCII
letters, digits, `_` and `-`, containing a `SKILL.md` document and optionally
`scripts/*.cmm` PRACTICE scripts. Skills are discovered on every resource
request and every `run_skill_script` call, so adding or removing a skill
mid-session takes effect without a restart.

- `trace32://skills` lists the discovered skills and their scripts;
- `trace32://skills/<name>` serves that skill's `SKILL.md`;
- `run_skill_script` runs `scripts/<script_name>.cmm` from that skill.

Paths are validated and canonicalized: a skill directory or script that
resolves outside its configured root is never listed or run. With the `strict`
execution policy, `run_skill_script` additionally requires the script header
`; {"strict": true}`; a script that does not declare it is refused before any
request reaches TRACE32.

```bash
lauterbach-trace32-mcp --skills ~/.trace32-skills --skills ./project-skills
# or: T32_SKILLS=~/.trace32-skills:./project-skills lauterbach-trace32-mcp
```

---

## Error handling

A failed call returns `isError=true` with one JSON text block:

```json
{
  "error": "FunctionError",
  "message": "TRACE32 function evaluation failed: wrong parameter type",
  "suggestion": "PRACTICE arguments are type-classed: a bare 0x... literal is INTEGER and ADDRESS-class parameters reject it. Use P:0x... (program space) or D:0x... (data space), or a symbol name; ..."
}
```

The stable error categories are:

| Error type | Typical cause | Default suggestion |
|---|---|---|
| `RuntimeError` | Not connected | Call the `connect` tool first |
| `ApiConnectionError` | Connection lost or transport failure | Call `connect` again |
| `CommandError` | PRACTICE command rejected | Check the command; specific messages get targeted advice |
| `FunctionError` | PRACTICE function evaluation failed | The function may not exist or the target may not be halted; try `break_` |
| `MemoryReadAccessError` | Memory read failed | Halt the target and check address/access class |
| `MemoryWriteAccessError` | Memory write failed | The region may be read-only or protected |
| `RegisterError` | Register access failed or name unknown | Halt the target and check the name; AArch64 SPR advice is added for known messages |
| `BreakpointError` | Set/delete/verify failed | Check the address and breakpoint type |
| `SymbolError` | Symbol lookup failed | Load debug symbols first |
| `VariableError` | Variable access failed | Load symbols and halt the target |
| `PracticeError` | CMM script failure | Check the script path and PRACTICE syntax |
| `ApiError` | Unmapped TRACE32 status | Try `ping` or reconnect |
| `TimeoutError` | Operation deadline exceeded | Check whether the target is halted |
| `ValueError` | Missing, malformed, or out-of-range argument | Check the tool's input schema |
| `NotImplementedError` | Unsupported operation | No suggestion is added |

Message patterns replace the default suggestion:

- `symbol not found` → load symbols with
  `run_command("Data.LOAD.ELF <path> /nocode")`.
- `wrong parameter type` plus `address` → use `P:0x...`, `D:0x...`, or a
  symbol; use `query_symbol_by_address` for reverse lookup.
- `unknown register name` / `register not found` → use the AArch64 SPR access
  class; `FP` is `X29`.
- `bus error at address SPR:` → the SPR is not defined in the loaded PER file
  or is inaccessible in the current debug state; do not guess other SPR
  addresses.
- `unknown command` → the command name does not exist (not a syntax error);
  window commands such as `List.Asm`/`Data.View` only refresh PowerView.
- `bus error at address` → the target rejected the access (unmapped,
  read-only, protected, or wrong access class); for `Data.load.elf`, consider
  `/Nocode` to load symbols only.
- `target running` → call `break_` first; `run_until` already handles this.
- `no breakpoint exists` / `still listed` → the delete did not happen or did
  not take effect; inspect `list_breakpoints` and retry.

---

## Behavior notes and design choices

| Area | Behavior |
|---|---|
| Transport | Native Rust RCL implementation; TCP and UDP are supported |
| `set_breakpoint_at_symbol` | Resolves a symbol (or accepts an address literal), then uses the typed breakpoint object API; unresolvable symbols fail |
| `delete_breakpoint` | Verifies existence before deleting and disappearance afterwards; TRACE32's fake success is not trusted |
| `go_return` | Falls back to `Go.Up` when TRACE32 cannot compute a return point (`fallback: "go_up"`) |
| `run_until` | Stops an already-running target and retries; timeout responses include the current PC/function/source context |
| AArch64 registers | `FP` maps to `X29`; known system registers use the SPR access class; `evaluate_function("Register(...)")` follows the same rules |
| `evaluate_expression` | Keeps `value: null` on failure but adds an `error` field |
| `query_symbol_by_address` | Adds `client_note` when the address is not a symbol start |
| `list_functions` / `list_global_variables` | `count` comes from `sYmbol.COUNT()` over all symbol types; `items` is always empty |
| `disassemble` | Returns raw instruction bytes plus the CPU name, not decoded text |
| `run_command` | Passes commands through unchanged; no automatic `/Nocode` or window-command rewriting |
| Address literals | `0x...` is hexadecimal, bare digits are decimal, and JSON numbers are used as their numeric value |
| Typed writes | Integer values are range-checked; fractional values, strings, and booleans are rejected |
| `read_variable` / `write_variable` | Scalar-only; use `read_memory` for arrays and ranges |
| `get_message` | Reads TRACE32's current message line (same line repeats until cleared; not a FIFO pop — live-verified on R.2023.02) |
| `run_lua_script` | Requires a TRACE32 build with integrated Lua; a build without it fails with `T32_ERR_STD_FATAL` |

---

## Development

```bash
# Build
cargo build

# Unit and integration tests; no debugger required
cargo test

# Static checks required before committing
cargo clippy --all-targets -- -D warnings
cargo fmt --check

# Dependency license gate (no extra tooling required)
python3 scripts/check_licenses.py

# Release build + verify the release binary end-to-end
# (MCP handshake, tools list, live tool calls against a running TRACE32)
cargo build --release
python3 scripts/release_verify.py

# Run the server with verbose logs
cargo run -- -v
```

After changing dependencies, regenerate `THIRD_PARTY_NOTICES.md` with
`python3 scripts/generate_third_party_notices.py`.

The automated suite covers the wire codecs, RCL loopback behavior, model
codecs, argument parsing, error mapping, the frozen 62-tool contract, the MCP
server/resources surface, all tool handlers (through pure helpers and loopback
peers), and binary/stdio smoke tests. Code paths that need a real TRACE32
(connection handshake against hardware, live register/memory access) are not
part of the default suite; the `#[ignore]` live tests additionally require
`T32_INTEGRATION=1`:

```bash
# Basic connectivity smoke test
T32_INTEGRATION=1 T32_HOST=localhost T32_PORT=20000 \
  cargo test --test integration_t32 -- --ignored --nocapture

# Full 62-tool live harness: every tool against a running TRACE32.
# T32_LIVE_WRITES=1 enables the real memory/register writes;
# T32_SETUP_CMM=<board.cmm> brings the target up first (SYStem.Up + ELF load).
T32_INTEGRATION=1 T32_LIVE_WRITES=1 T32_SETUP_CMM=D:/board.cmm \
  cargo test --test live_t32 -- --ignored --nocapture
```

See `docs/live-verification-report.md` for the live verification methodology
and results (the recorded 2026-12-05 run passed 58 of its 59 tools;
`run_lua_script` is limited by the Lua-less TRACE32 build used there, and the
later `run_skill_script` probe has not been executed yet).

### Project layout

| Path | Contents |
|---|---|
| `src/main.rs` | CLI entry point: configuration, stderr logging, and transport selection (stdio or HTTP) |
| `src/lib.rs` | Library target exports used by integration tests |
| `src/config.rs` | CLI/environment configuration and defaults |
| `src/skills.rs` | Skill discovery, containment checks, and manifest rendering |
| `src/wire/` | Remote API codecs: byte cursor, TCP frames, request/response packets, UDP fragments |
| `src/rcl/` | Typed RCL client: TCP/UDP transports, target-state mapping; `op/` holds the `RclClient` operations split by domain (`breakpoint`, `lua`, `memory`, `practice`, `register`, `session`, `symbol`, `trace`, `translate`, `variable`, `window`) |
| `src/model/` | Address, register, breakpoint, symbol, variable, PRACTICE result, and AArch64 SPR models |
| `src/error/` | Typed `Error` hierarchy, status mapping, and actionable suggestions |
| `src/util/` | Hex/ASCII helpers, typed memory conversion, cached PDF extraction |
| `src/catalog/` | Single ordered source of metadata for all 62 tools: 17 category modules declaring each tool's name, description, arguments, policy class, and handler |
| `src/schema/` | Projects the catalog into `rmcp` tool declarations: shared `instance` selector, JSON input schemas, and policy-derived annotations |
| `src/tools/` | Tool handlers, argument parsing, dispatch registry derived from the catalog, policy gating, and instance registry; split handler directories: `composite/` (context/stack/memory/symbols/snapshot), `register/` (codec/probe/focus/read/write), `practice/` (commands/script/messages/runner/macros) |
| `src/mcp/` | `ServerHandler`, resources (docs, skills, hints), hints loading, server instructions, and the Streamable HTTP transport |
| `tests/` | Wire/RCL/model/util contract tests, skill discovery and tool tests, tool and MCP contract tests, CLI and stdio smoke tests; opt-in live tests (`integration_t32` connectivity, `live_t32` full 61-tool harness, `live_probe` hardware-behavior probes) |
| `scripts/` | `check_licenses.py` (license gate), `generate_third_party_notices.py`, `release_verify.py` (release-binary end-to-end verification) |
| `docs/protocol-spec.md` | Remote API wire protocol specification |
| `docs/tool-spec.md` | Tool behavior contract (inputs, result shapes, errors, fixed texts) |
| `docs/spec.md` | Architecture index and test strategy |
| `docs/live-verification-report.md` | Live (real-hardware) verification methodology and results |
| `docs/provenance.md` | Sources, clean-room process, and similarity-audit record |

---

## Trademarks

Lauterbach, TRACE32 and TRACE32 PowerView are trademarks or registered
trademarks of Lauterbach GmbH. This project is an independent, unofficial
implementation and is not affiliated with, endorsed by, or sponsored by
Lauterbach GmbH.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).

Copyright 2026 Daniel Song.

See [NOTICE](NOTICE) for attribution and
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for dependency licenses.
