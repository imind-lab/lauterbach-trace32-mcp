#!/usr/bin/env python3
"""Release-binary verification for lauterbach-trace32-mcp.

Drives the release exe over stdio MCP and checks the surfaces that matter
for a release: initialize handshake, tools/list (59 tools), resources/list,
live tool calls against a running TRACE32 instance, structured error
contract for unknown tools, and clean exit on stdin EOF.

Usage:
    python scripts/release_verify.py [path-to-exe]

Environment:
    T32_HOST   (default localhost)   TRACE32 Remote API host
    T32_PORT   (default 20000)       Remote API port
    T32SYS     (default C:\\T32)      TRACE32 install dir (pdf/, *.per)

Exit code 0 = all checks passed.
"""

import json
import os
import subprocess
import sys
import threading
import time

EXE_DEFAULT = os.path.join(
    os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
    "target",
    "release",
    "lauterbach-trace32-mcp.exe"
    if os.name == "nt"
    else "lauterbach-trace32-mcp",
)
EXE = sys.argv[1] if len(sys.argv) > 1 else EXE_DEFAULT
HOST = os.environ.get("T32_HOST", "localhost")
PORT = os.environ.get("T32_PORT", "20000")
T32SYS = os.environ.get("T32SYS", r"C:\T32")

proc = subprocess.Popen(
    [EXE, "-H", HOST, "-p", PORT, "--t32-dir", T32SYS],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    encoding="utf-8",
)

responses = {}
stderr_lines = []
lock = threading.Lock()


def read_stdout():
    for line in proc.stdout:
        line = line.strip()
        if not line:
            continue
        with lock:
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                responses.setdefault("_unparseable", []).append(line)
                continue
            if "id" in msg:
                responses[msg["id"]] = msg


def read_stderr():
    for line in proc.stderr:
        with lock:
            stderr_lines.append(line.rstrip())


threading.Thread(target=read_stdout, daemon=True).start()
threading.Thread(target=read_stderr, daemon=True).start()


def send(obj):
    proc.stdin.write(json.dumps(obj) + "\n")
    proc.stdin.flush()


def wait_for(rid, timeout=30.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        with lock:
            if rid in responses:
                return responses[rid]
        time.sleep(0.05)
    raise TimeoutError(f"no response for id {rid} in {timeout}s")


check_failures = []
next_id = [1]


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f" | {detail}" if detail else ""))
    if not ok:
        check_failures.append(name)


def request(method, params=None, timeout=30.0):
    rid = next_id[0]
    next_id[0] += 1
    msg = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None:
        msg["params"] = params
    send(msg)
    return wait_for(rid, timeout)


def call_tool(name, args=None, timeout=60.0):
    return request("tools/call", {"name": name, "arguments": args or {}}, timeout)


# 1. initialize
r = request(
    "initialize",
    {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "release-verify", "version": "0"},
    },
)
result = r.get("result", {})
check(
    "initialize handshake",
    "serverInfo" in result,
    f"server={result.get('serverInfo', {}).get('name')} "
    f"protocol={result.get('protocolVersion')}",
)
check(
    "instructions present",
    bool(result.get("instructions")),
    f"instructions length {len(result.get('instructions', ''))} chars",
)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})

# 2. tools/list -> 59 tools, every one with an object inputSchema
r = request("tools/list")
tools = r.get("result", {}).get("tools", [])
check("tools/list count == 59", len(tools) == 59, f"got {len(tools)}")
all_have_schema = all(t.get("inputSchema", {}).get("type") == "object" for t in tools)
check("all tools have object inputSchema", all_have_schema)

# 3. resources/list -> docs (when t32-dir has pdf/) + hints
r = request("resources/list")
uris = [res.get("uri") for res in r.get("result", {}).get("resources", [])]
check(
    "resources/list has docs + hints",
    any(str(u).startswith("trace32://docs") for u in uris)
    and any(str(u) == "trace32://hints" for u in uris),
    f"{len(uris)} resources",
)

# 4. live tool calls against the running TRACE32
r = call_tool("connect")
text = r["result"]["content"][0]["text"]
check("tools/call connect (live)", text == "Connected to TRACE32 debugger.", text)
check("connect result isError=false", r["result"].get("isError") is not True)

r = call_tool("ping")
text = r["result"]["content"][0]["text"]
check("tools/call ping (live)", "reachable" in text, text)

r = call_tool("get_system_info")
text = r["result"]["content"][0]["text"]
check("tools/call get_system_info (live)", "CortexA53" in text, text)

r = call_tool("read_register", {"name": "PC"})
text = r["result"]["content"][0]["text"]
check("tools/call read_register PC (live)", '"unit":"CPU"' in text, text)

r = call_tool("set_practice_macro", {"name": "rel_verify", "value": "ok"})
text = r["result"]["content"][0]["text"]
check("tools/call set_practice_macro (live)", '"value":"ok"' in text, text)

r = call_tool("get_practice_macro", {"name": "rel_verify"})
text = r["result"]["content"][0]["text"]
check("tools/call get_practice_macro (live)", '"value":"ok"' in text, text)

# 4b. unknown T32 command (List.VIEW does not exist in R.2023.02) ->
# structured error whose suggestion points at the bundled docs tools, so an
# agent can self-correct without leaving the MCP toolset
r = call_tool("run_command", {"command": "List.VIEW"})
result = r.get("result", {})
payload = {}
try:
    payload = json.loads(result.get("content", [{}])[0].get("text", ""))
except (json.JSONDecodeError, IndexError):
    pass
check(
    "unknown T32 command -> actionable suggestion",
    result.get("isError") is True
    and "search_trace32_docs" in payload.get("suggestion", ""),
    f"error={payload.get('error')} suggestion has docs tool="
    f"{'search_trace32_docs' in payload.get('suggestion', '')}",
)

# 5. unknown tool -> structured error tool result (project contract);
# the connection must stay usable afterwards (checked before disconnect)
r = call_tool("no_such_tool")
result = r.get("result", {})
payload = {}
try:
    payload = json.loads(result.get("content", [{}])[0].get("text", ""))
except (json.JSONDecodeError, IndexError):
    pass
check(
    "unknown tool -> isError tool result (contract)",
    result.get("isError") is True and payload.get("error") == "ValueError",
    f"isError={result.get('isError')} payload.error={payload.get('error')}",
)
r = call_tool("ping")
check("connection survives unknown tool", "reachable" in r["result"]["content"][0]["text"])

r = call_tool("disconnect")
text = r["result"]["content"][0]["text"]
check("tools/call disconnect (live)", "Disconnected" in text, text)

# 6. clean shutdown on stdin EOF
proc.stdin.close()
code = proc.wait(timeout=15)
check("clean exit on stdin EOF", code == 0, f"exit code {code}")

time.sleep(0.2)
with lock:
    unparseable = responses.get("_unparseable", [])
check("stdout only carried JSON-RPC", not unparseable, str(unparseable[:2]))
quiet = not stderr_lines
check(
    "stderr quiet at default log level",
    quiet,
    f"{len(stderr_lines)} lines: {stderr_lines[:2]}",
)

if check_failures:
    print(f"FAILURES: {len(check_failures)} -> {check_failures}")
    sys.exit(1)
print("ALL CHECKS PASSED")
