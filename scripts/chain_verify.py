#!/usr/bin/env python3
"""Chain board bring-up and release_verify back-to-back inside the ~20s window.

The target board (2026-12-10 state) keeps its debug connection for roughly 20
seconds after the board script brings it up (see docs/live-verification-report.md
§10). release_verify's live section takes ~10 seconds, so bringing the system up
and immediately launching the verifier completes inside the window.

Usage: python scripts/chain_verify.py   (requires a running TRACE32 on :20000)
"""
import json, os, subprocess, sys, threading, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, "target", "release", "lauterbach-trace32-mcp.exe")
proc = subprocess.Popen([EXE, "-H", "localhost", "-p", "20000", "--t32-dir", "C:\\T32"],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE, text=True, encoding="utf-8")
responses = {}
lock = threading.Lock()

def reader():
    for line in proc.stdout:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if "id" in msg:
            with lock:
                responses[msg["id"]] = msg

threading.Thread(target=reader, daemon=True).start()

def send(obj):
    proc.stdin.write(json.dumps(obj) + "\n")
    proc.stdin.flush()

nid = [1]
def call_tool(name, args=None, timeout=180.0):
    rid = nid[0]; nid[0] += 1
    send({"jsonrpc": "2.0", "id": rid, "method": "tools/call",
          "params": {"name": name, "arguments": args or {}}})
    deadline = time.time() + timeout
    while time.time() < deadline:
        with lock:
            if rid in responses:
                r = responses[rid]
                try:
                    return r["result"]["content"][0]["text"]
                except (KeyError, IndexError):
                    return json.dumps(r)
        time.sleep(0.05)
    return "TIMEOUT"

send({"jsonrpc": "2.0", "id": 0, "method": "initialize",
      "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                 "clientInfo": {"name": "chain", "version": "0"}}})
time.sleep(0.3)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})

print("connect:", call_tool("connect"))
print("board script:", call_tool("run_practice_script",
      {"script_path": "D:\\yundu_fw_load.cmm", "timeout": 120}, timeout=180)[:80])
print("state:", call_tool("get_state"))
print("disconnect:", call_tool("disconnect"))
proc.stdin.close()
proc.wait(timeout=15)

env = dict(os.environ)
env["T32SYS"] = "C:\\T32"
r = subprocess.run([sys.executable, os.path.join(ROOT, "scripts", "release_verify.py")],
                   env=env, capture_output=True, text=True, encoding="utf-8",
                   errors="replace", timeout=240)
print(r.stdout)
print(r.stderr[-500:] if r.stderr else "", file=sys.stderr)
sys.exit(r.returncode)
