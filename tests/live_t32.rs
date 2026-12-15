// SPDX-License-Identifier: Apache-2.0

//! Opt-in full live verification: drive all 62 tools through the real MCP
//! dispatch path against a live TRACE32 Remote API endpoint.
//!
//! This is the companion of `integration_t32.rs` for whole-tool flushing.
//! It is `#[ignore]` by default and additionally requires `T32_INTEGRATION=1`:
//!
//! ```bash
//! T32_INTEGRATION=1 T32_HOST=localhost T32_PORT=20000 \
//!     cargo test --test live_t32 -- --ignored --nocapture
//! ```
//!
//! The server runs in-process (duplex pipe, real rmcp client), configured like
//! the CLI would: T32_DIR defaults to `C:\T32` on Windows or `~/t32`
//! elsewhere, and the endpoint must have `RCL=NETTCP/NETASSIST` enabled.
//!
//! Each tool call is wrapped in a short deadline so one hung RCL exchange
//! cannot stall the whole run. Tools whose side effects are risky on a live
//! session (memory/register writes, `reset_cpu`) are skipped unless
//! `T32_LIVE_WRITES=1` explicitly opts in. Setting `T32_SETUP_CMM=<path>`
//! first runs a board bring-up script (SYStem.Up + Data.LOAD.Elf) through
//! `run_practice_script`, so device commands act on a live target; on a
//! board whose debug connection drops shortly after bring-up (2026-12-10
//! state: ~20 s survival window, see docs/live-verification-report.md §10)
//! the harness re-runs the bring-up before every target-touching tool
//! section via [`bring_up_target`]. The
//! output is a per-tool verdict line plus a closing summary; the harness
//! never panics on a tool result (only on harness-level failures).

use std::path::PathBuf;
use std::time::Duration;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::{schema, tools};
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientConfig};
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn integration_enabled() -> bool {
    std::env::var("T32_INTEGRATION").as_deref() == Ok("1")
}

fn default_t32_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("T32SYS") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        PathBuf::from("C:\\T32")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("~/t32")
    }
}

fn real_pdftotext() -> Option<PathBuf> {
    std::env::var_os("T32_PDFTOTEXT").map(PathBuf::from).or({
        #[cfg(windows)]
        {
            let candidate =
                PathBuf::from(r"C:\Users\daniel\.trace32-agent\poppler\bin\pdftotext.exe");
            candidate.is_file().then_some(candidate)
        }
        #[cfg(not(windows))]
        {
            None
        }
    })
}

fn live_config() -> Config {
    let host = env_or("T32_HOST", "localhost");
    let port: u16 = env_or("T32_PORT", "20000").parse().expect("T32_PORT u16");
    // Per-RCL-exchange deadline; keepalives do not extend it, so long-running
    // practice scripts must pass an explicit per-call `timeout` argument.
    let timeout_secs: f64 = env_or("T32_TIMEOUT", "20")
        .parse()
        .expect("T32_TIMEOUT secs");
    Config {
        host,
        port,
        protocol: Protocol::Tcp,
        // Generous per-RCL-exchange deadline: a real debugger can be slow to
        // answer, but 20s still bounds one hung call.
        timeout: Duration::from_secs_f64(timeout_secs),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: default_t32_dir(),
        hints: None,
        cache_dir: std::env::temp_dir().join("t32-live-cache"),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

async fn connect_server(config: Config) -> rmcp::service::RunningService<RoleClient, ClientConfig> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let program = std::env::var_os("T32_PDFTOTEXT")
            .map(PathBuf::from)
            .or_else(real_pdftotext);
        let server = match program {
            Some(program) => T32Server::new(config).with_pdftotext(program),
            None => T32Server::new(config),
        };
        if let Ok(server) = rmcp::serve_server(server, server_transport).await {
            let _ = server.waiting().await;
        }
    });
    ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client should initialize")
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.to_owned())
        .unwrap_or_else(|| "<no text block>".to_owned())
}

/// One tool verdict.
struct Verdict {
    tool: &'static str,
    outcome: &'static str, // PASS / ERROR / TIMEOUT / SKIP / HARNESS_OK
    detail: String,
}

impl Verdict {
    fn pass(tool: &'static str, detail: String) -> Self {
        Self {
            tool,
            outcome: "PASS",
            detail,
        }
    }
    fn err(tool: &'static str, detail: String) -> Self {
        Self {
            tool,
            outcome: "ERROR",
            detail,
        }
    }
    fn timeout(tool: &'static str) -> Self {
        Self {
            tool,
            outcome: "TIMEOUT",
            detail: "exceeded the per-call deadline".to_owned(),
        }
    }
    fn skip(tool: &'static str, detail: &str) -> Self {
        Self {
            tool,
            outcome: "SKIP",
            detail: detail.to_owned(),
        }
    }
}

/// Call a tool, returning a Verdict. Success/structured-error are both
/// "observed"; only a deadline breach or a decode failure is TIMEOUT.
async fn run_tool(
    client: &rmcp::service::RunningService<RoleClient, ClientConfig>,
    name: &'static str,
    args: Value,
) -> Verdict {
    run_tool_deadline(client, name, args, Duration::from_secs(35)).await
}

/// [`run_tool`] with an explicit per-call deadline (used by the long-running
/// target bring-up script).
async fn run_tool_deadline(
    client: &rmcp::service::RunningService<RoleClient, ClientConfig>,
    name: &'static str,
    args: Value,
    deadline: Duration,
) -> Verdict {
    let request = CallToolRequestParams::new(name.to_owned())
        .with_arguments(args.as_object().cloned().unwrap_or_default());
    match tokio::time::timeout(deadline, client.call_tool(request)).await {
        Err(_) => Verdict::timeout(name),
        Ok(Err(e)) => Verdict::err(name, format!("protocol layer error: {e}")),
        Ok(Ok(result)) => {
            let text = text_of(&result);
            if result.is_error == Some(true) {
                // A structured T32 error is a valid, observable outcome.
                Verdict::err(name, text)
            } else {
                Verdict::pass(name, text)
            }
        }
    }
}

/// Bring the target system up via the optional board script (T32_SETUP_CMM)
/// and finish the ELF load. The script runs SYStem.Up + board config + (its
/// own) ELF load; on this board it aborts at a known OCM-ECC write before
/// its load/entry lines, so the FINISH steps load the firmware explicitly
/// (full load, then symbol-only fallback) and park the PC at the firmware
/// entry only when code is actually in memory.
///
/// The board's debug connection (2026-12-10 state, see
/// docs/live-verification-report.md §10) survives only ~20 s after
/// bring-up, so the harness calls this again before every target-touching
/// tool section. Without T32_SETUP_CMM this is a no-op.
async fn bring_up_target(client: &rmcp::service::RunningService<RoleClient, ClientConfig>) {
    let Ok(script) = std::env::var("T32_SETUP_CMM") else {
        return;
    };
    println!("setup script: {script}");
    // Start from the same state as a fresh PowerView session; an already-up
    // or running target makes some board scripts abort (for example with a
    // bus error while re-resetting).
    let _ = run_tool(client, "run_command", json!({"command": "SYStem.Down"})).await;
    let setup = run_tool_deadline(
        client,
        "run_practice_script",
        json!({"script_path": script, "timeout": 420}),
        Duration::from_secs(450),
    )
    .await;
    println!("[SETUP  ] {}", setup.detail);
    let mut loaded = setup.outcome == "PASS";
    if !loaded {
        eprintln!("setup did not complete; finishing the bring-up manually");
        let load = run_tool(
            client,
            "run_command",
            json!({"command": "Data.LOAD.Elf D:\\yunduh_asic.elf"}),
        )
        .await;
        println!("[FINISH ] Data.LOAD.Elf -> {}", load.detail);
        loaded = load.outcome == "PASS";
        if !loaded {
            // The board's memory state at the ELF's load segments is not
            // stable across resets (live-observed: the same load passes in
            // one session and bus-errors at NSX:0x0--0xFF in the next). A
            // symbol-only load keeps the variable and symbol tools
            // exercisable regardless.
            let noc = run_tool(
                client,
                "run_command",
                json!({"command": "Data.LOAD.Elf D:\\yunduh_asic.elf /NoCODE"}),
            )
            .await;
            println!("[FINISH ] Data.LOAD.Elf /NoCODE -> {}", noc.detail);
        }
    }
    // Only jump to the firmware entry when its code is actually in memory;
    // with a symbol-only load the reset vector leaves the boot context,
    // where the step family is exercisable (verified in earlier rounds)
    // instead of stuck on an unloaded 0x4.
    if loaded {
        for cmd in [
            "register.set pc 0x4 /CORE 0.",
            "register.set pc 0x4 /CORE 1.",
        ] {
            let finish = run_tool(client, "run_command", json!({"command": cmd})).await;
            println!("[FINISH ] {cmd} -> {}", finish.detail);
        }
    }
    // Clear breakpoints left over from earlier sessions and sections: T32
    // keeps them across client disconnects, and a stale breakpoint in a
    // region that the current board state cannot map makes `go`/`run_until`
    // fail with a bus error before the tools even run.
    let _ = run_tool(
        client,
        "run_command",
        json!({"command": "Break.DELETE /ALL"}),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn all_tools_against_a_live_debugger() {
    if !integration_enabled() {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }

    let config = live_config();
    println!(
        "live target: {}:{} (T32SYS={})",
        config.host,
        config.port,
        config.t32_dir.display()
    );

    let client = connect_server(config.clone()).await;

    let mut verdicts: Vec<Verdict> = Vec::new();

    // Connection/session tools first.
    verdicts.push(run_tool(&client, "connect", json!({})).await);
    verdicts.push(run_tool(&client, "ping", json!({})).await);
    // instance management only inspects/controls slots; listing is safe while
    // the default session is open.
    verdicts.push(run_tool(&client, "manage_instances", json!({"action": "list"})).await);
    // NOTE: get_state/get_context/snapshot are moved to the END (see below):
    // on this live debugger, an unanswered T32_GetState wedges the RCL
    // session, so every other tool is exercised first.
    verdicts.push(run_tool(&client, "get_message", json!({})).await);

    // Optional target bring-up (and per-section re-up on the degraded
    // board; see `bring_up_target`).
    bring_up_target(&client).await;

    // Execution control. The target is halted after setup (SYStem.Up stops
    // at the entry point); alternate go/break_ so every run-family tool
    // starts from a halted target and can report its success path.
    for (tool, args) in [
        ("go", json!({})),
        ("break_", json!({})),
        ("go_up", json!({})),
        ("break_", json!({})),
        ("go_return", json!({})),
        ("break_", json!({})),
        ("step", json!({})),
        ("step_asm", json!({})),
        ("step_hll", json!({})),
        ("step_over", json!({})),
        ("break_", json!({})),
    ] {
        verdicts.push(run_tool(&client, tool, args).await);
    }

    // PRACTICE.
    bring_up_target(&client).await;
    verdicts.push(
        run_tool(
            &client,
            "run_command",
            json!({"command": "PRINT \"mcp-live-ok\""}),
        )
        .await,
    );
    verdicts.push(run_tool(&client, "evaluate_function", json!({"function": "CPU()"})).await);
    verdicts.push(run_tool(&client, "get_practice_state", json!({})).await);
    verdicts.push(run_tool(&client, "stop_practice_script", json!({})).await);

    // Memory (read-only attempts; on a down target structured errors expected).
    bring_up_target(&client).await;
    verdicts.push(
        run_tool(
            &client,
            "read_memory",
            json!({"address": "D:0x0", "length": 16}),
        )
        .await,
    );
    verdicts.push(
        run_tool(
            &client,
            "read_memory_typed",
            json!({"address": "D:0x0", "type": "uint32"}),
        )
        .await,
    );
    verdicts.push(
        run_tool(
            &client,
            "read_string",
            json!({"address": "D:0x0", "max_length": 16}),
        )
        .await,
    );
    verdicts.push(
        run_tool(
            &client,
            "dump_memory_formatted",
            json!({"address": "D:0x0", "length": 16}),
        )
        .await,
    );

    // Registers.
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "read_register", json!({"name": "PC"})).await);
    verdicts.push(run_tool(&client, "read_all_registers", json!({})).await);

    // Breakpoints.
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "list_breakpoints", json!({})).await);
    verdicts.push(run_tool(&client, "set_breakpoint", json!({"address": "0x1000"})).await);
    verdicts.push(
        run_tool(
            &client,
            "set_breakpoint_at_symbol",
            json!({"symbol": "main"}),
        )
        .await,
    );
    verdicts.push(run_tool(&client, "delete_breakpoint", json!({"address": "0x1000"})).await);

    // Variables & symbols. `g_mode` is a real 4-byte global in the loaded
    // .data of D:\yunduh_asic.elf (verified from its symbol table), so the
    // variable tools exercise their success paths: read it, write it back.
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "read_variable", json!({"name": "g_mode"})).await);
    verdicts.push(
        run_tool(
            &client,
            "write_variable",
            json!({"name": "g_mode", "value": 0}),
        )
        .await,
    );
    verdicts.push(run_tool(&client, "query_symbol_by_name", json!({"name": "main"})).await);
    verdicts.push(
        run_tool(
            &client,
            "query_symbol_by_address",
            json!({"address": "0x0"}),
        )
        .await,
    );

    // PRACTICE macros.
    verdicts.push(
        run_tool(
            &client,
            "set_practice_macro",
            json!({"name": "mcp_verify", "value": "1"}),
        )
        .await,
    );
    verdicts.push(run_tool(&client, "get_practice_macro", json!({"name": "mcp_verify"})).await);

    // Composite tools (graceful degradation expected).
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "get_source_location", json!({})).await);
    verdicts.push(run_tool(&client, "evaluate_expression", json!({"expression": "1+1"})).await);
    verdicts.push(run_tool(&client, "get_system_info", json!({})).await);
    verdicts.push(run_tool(&client, "backtrace", json!({})).await);
    verdicts.push(
        run_tool(
            &client,
            "disassemble",
            json!({"address": "P:0x0", "count": 4}),
        )
        .await,
    );
    verdicts.push(run_tool(&client, "list_functions", json!({})).await);
    verdicts.push(run_tool(&client, "list_global_variables", json!({})).await);
    verdicts.push(
        run_tool(
            &client,
            "search_memory",
            json!({"start_address": "0x0", "end_address": "0x10", "pattern": "cafe"}),
        )
        .await,
    );

    // Docs (filesystem-backed; requires T32SYS pdf + pdftotext).
    verdicts.push(run_tool(&client, "list_trace32_docs", json!({})).await);
    verdicts.push(
        run_tool(
            &client,
            "search_trace32_docs",
            json!({"query": "Remote API"}),
        )
        .await,
    );

    // Peripheral files.
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "list_per_files", json!({})).await);
    let per = config.t32_dir.join("per_prog.per");
    let per = if per.is_file() {
        per.to_string_lossy().into_owned()
    } else {
        "demo/per/ltx970.per".to_owned()
    };
    verdicts.push(run_tool(&client, "load_per_file", json!({"file_path": per})).await);
    verdicts.push(run_tool(&client, "per_read_register", json!({"address": "D:0x0"})).await);

    // Trace.
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "get_trace_state", json!({})).await);
    verdicts.push(run_tool(&client, "read_trace", json!({"count": 8})).await);

    // Window + Lua + translate.
    bring_up_target(&client).await;
    verdicts.push(run_tool(&client, "get_window_content", json!({"command": "List"})).await);
    // SNOOPer diagnosis: the workflow runs regardless of the target state;
    // on a down target the capture is empty and the result carries the
    // empty-capture note (on a running target it samples PC records).
    verdicts.push(run_tool(&client, "snoop_pc", json!({"duration": 0.5})).await);
    let lua = std::env::temp_dir().join("t32-mcp-live-hello.lua");
    std::fs::write(&lua, "return 1+1\n").expect("write scratch lua");
    verdicts.push(
        run_tool(
            &client,
            "run_lua_script",
            json!({"script_path": lua.to_string_lossy()}),
        )
        .await,
    );
    verdicts.push(
        run_tool(
            &client,
            "address_translate",
            json!({"address": "D:0x1000", "translation": "physical"}),
        )
        .await,
    );

    // Write/risky tools: attempted only when explicitly enabled. The write
    // targets are inside the ELF's zero-initialized RW segment (bss, no file
    // data) and a general-purpose register, so nothing loaded from the ELF
    // is corrupted: address 0x41F000 lies in the 0x400000..0x420000 RW
    // segment of yunduh_asic.elf.
    bring_up_target(&client).await;
    if std::env::var("T32_LIVE_WRITES").as_deref() == Ok("1") {
        verdicts.push(
            run_tool(
                &client,
                "write_memory",
                json!({"address": "D:0x41F000", "data": "deadbeef"}),
            )
            .await,
        );
        verdicts.push(
            run_tool(
                &client,
                "write_memory_typed",
                json!({"address": "D:0x41F004", "type": "uint32", "value": 0}),
            )
            .await,
        );
        verdicts.push(
            run_tool(
                &client,
                "write_register",
                json!({"name": "X0", "value": 42}),
            )
            .await,
        );
    } else {
        for tool in ["write_memory", "write_memory_typed", "write_register"] {
            verdicts.push(Verdict::skip(
                tool,
                "side-effecting on a live session; set T32_LIVE_WRITES=1 to enable",
            ));
        }
    }

    // PRACTICE script via a scratch CMM (safe PRINT-only).
    let script = std::env::temp_dir().join("t32-mcp-live-hello.cmm");
    std::fs::write(&script, "PRINT \"mcp-live-script-ok\"\n").expect("write scratch cmm");
    verdicts.push(
        run_tool(
            &client,
            "run_practice_script",
            json!({"script_path": script.to_string_lossy()}),
        )
        .await,
    );

    // Skill scripts need a configured skills root; record the documented
    // skip when the live config has none. With a root, run its first listed
    // script so the tool's full path is exercised.
    let skills = lauterbach_trace32_mcp::skills::SkillCatalog::new(config.skills.clone()).skills();
    let first_script = skills.first().and_then(|skill| {
        skill
            .scripts
            .first()
            .map(|script| (skill.name.clone(), script.clone()))
    });
    match first_script {
        Some((skill_name, script_name)) => {
            verdicts.push(
                run_tool(
                    &client,
                    "run_skill_script",
                    json!({"skill_name": skill_name, "script_name": script_name}),
                )
                .await,
            );
        }
        None => verdicts.push(Verdict::skip("run_skill_script", "no skills configured")),
    }

    // State-dependent tools LAST: a hung T32_GetState wedges the live RCL
    // session, so these run only after every other tool has been exercised.
    bring_up_target(&client).await;
    verdicts.push(
        run_tool(
            &client,
            "run_until",
            json!({"target": "main", "timeout": 2.0}),
        )
        .await,
    );
    verdicts.push(run_tool(&client, "get_state", json!({})).await);
    verdicts.push(run_tool(&client, "get_context", json!({})).await);
    verdicts.push(run_tool(&client, "snapshot", json!({})).await);

    // reset_cpu runs last (before disconnect): a system reset can disrupt
    // the debug connection on some boards, so it must not be able to take
    // any other tool's result with it.
    bring_up_target(&client).await;
    if std::env::var("T32_LIVE_WRITES").as_deref() == Ok("1") {
        verdicts.push(run_tool(&client, "reset_cpu", json!({})).await);
    } else {
        verdicts.push(Verdict::skip(
            "reset_cpu",
            "side-effecting on a live session; set T32_LIVE_WRITES=1 to enable",
        ));
    }

    // Wrap up with an explicit disconnect (never an error).
    verdicts.push(run_tool(&client, "disconnect", json!({})).await);

    // Report.
    println!("\n--- live verification results ---");
    let mut pass = 0;
    let mut error = 0;
    let mut timeout = 0;
    let mut skip = 0;
    for v in &verdicts {
        match v.outcome {
            "PASS" => pass += 1,
            "ERROR" => error += 1,
            "TIMEOUT" => timeout += 1,
            "SKIP" => skip += 1,
            _ => {}
        }
        println!("[{:7}] {:24} {}", v.outcome, v.tool, v.detail);
    }
    println!("--- summary: {} tools ---", verdicts.len());
    println!(
        "PASS={pass} ERROR={error} TIMEOUT={timeout} SKIP={skip} (registered tools: {})",
        tools::registry().len()
    );
    println!(
        "schema claims {} tools; registry dispatches {}",
        schema::all().len(),
        tools::registry().len()
    );

    client.cancel().await.expect("cancel client");
}
