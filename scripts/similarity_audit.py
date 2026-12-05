#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Similarity audit for the independent rewrite.

Compares a candidate tree against a baseline tree using:
  * 20-token shingles for Rust/source code (comments stripped)
  * 8-token shingles for prose (ASCII words + CJK character bigrams)
  * longest consecutive token run for each reported match

Exit codes: 0 = clean, 1 = matches over threshold, 2 = usage/IO error.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

SCOPE_DIRS = ("src", "tests", "docs")
SCOPE_FILES = ("README.md", "CLAUDE.md")
CODE_EXTS = {".rs", ".py"}
PROSE_EXTS = {".md", ".txt"}
SKIP_DIRS = {".git", "target", "node_modules", ".worktrees"}

CODE_N = 20
PROSE_N = 8


def strip_rust_comments(text: str) -> str:
    out = []
    i = 0
    n = len(text)
    block = 0
    while i < n:
        if block:
            if text.startswith("/*", i):
                block += 1
                i += 2
            elif text.startswith("*/", i):
                block -= 1
                i += 2
            else:
                i += 1
            continue
        if text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
            continue
        if text.startswith("/*", i):
            block = 1
            i += 2
            continue
        # Keep string contents; they carry stable texts and protocol literals.
        if text[i] == '"':
            out.append(text[i])
            i += 1
            while i < n:
                out.append(text[i])
                if text[i] == "\\" and i + 1 < n:
                    out.append(text[i + 1])
                    i += 2
                    continue
                if text[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        out.append(text[i])
        i += 1
    return "".join(out)


CODE_TOKEN_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*|\d+|[^\sA-Za-z0-9_]")
WORD_RE = re.compile(
    r"[A-Za-z][A-Za-z0-9_]*|\d+(?:\.\d+)?|[㐀-䶿一-鿿]"
)


def code_tokens(text: str) -> list[str]:
    return [t.lower() for t in CODE_TOKEN_RE.findall(strip_rust_comments(text))]


def prose_tokens(text: str) -> list[str]:
    # Drop fenced code so protocol hex dumps do not dominate prose checks.
    text = re.sub(r"```.*?```", " ", text, flags=re.S)
    raw = WORD_RE.findall(text)
    out: list[str] = []
    i = 0
    while i < len(raw):
        tok = raw[i]
        if len(tok) == 1 and "㐀" <= tok <= "鿿":
            # CJK run: emit overlapping bigrams; a single char stays alone.
            j = i
            while j + 1 < len(raw) and len(raw[j + 1]) == 1 and "㐀" <= raw[j + 1] <= "鿿":
                j += 1
            run = raw[i : j + 1]
            if len(run) == 1:
                out.append(run[0])
            else:
                out.extend(run[k] + run[k + 1] for k in range(len(run) - 1))
            i = j + 1
        else:
            out.append(tok.lower())
            i += 1
    return out


@dataclass
class Entry:
    path: str
    kind: str  # "code" | "prose"
    tokens: list[str] = field(default_factory=list)
    shingles: dict[tuple[str, ...], int] = field(default_factory=dict)


def scoped_files(root: Path) -> list[Path]:
    files: list[Path] = []
    for d in SCOPE_DIRS:
        base = root / d
        if not base.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = [x for x in dirnames if x not in SKIP_DIRS]
            for name in filenames:
                p = Path(dirpath) / name
                if p.suffix.lower() in CODE_EXTS | PROSE_EXTS:
                    files.append(p)
    for name in SCOPE_FILES:
        p = root / name
        if p.is_file():
            files.append(p)
    return sorted(set(files))


def load_entries(root: Path) -> list[Entry]:
    entries: list[Entry] = []
    for p in scoped_files(root):
        try:
            text = p.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        kind = "code" if p.suffix.lower() in CODE_EXTS else "prose"
        toks = code_tokens(text) if kind == "code" else prose_tokens(text)
        n = CODE_N if kind == "code" else PROSE_N
        shingles: dict[tuple[str, ...], int] = {}
        for i in range(0, max(0, len(toks) - n + 1)):
            shingles.setdefault(tuple(toks[i : i + n]), i)
        entries.append(
            Entry(str(p.relative_to(root)), kind, toks, shingles)
        )
    return entries


def read_allowlist(path: Path | None) -> list[str]:
    if not path or not path.is_file():
        return []
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            out.append(line.lower())
    return out


def normalize_match(text: str) -> str:
    return " ".join(text.lower().split())


def allowed(text: str, allow: list[str]) -> bool:
    norm = normalize_match(text)
    return any(a in norm for a in allow)


def extend_run(
    a: list[str], b: list[str], ai: int, bi: int, n: int
) -> tuple[int, int, int]:
    """Return (start_a, start_b, length) of the maximal equal run around a match."""
    left = 0
    while ai - left - 1 >= 0 and bi - left - 1 >= 0 and a[ai - left - 1] == b[bi - left - 1]:
        left += 1
    right = n
    while ai + right < len(a) and bi + right < len(b) and a[ai + right] == b[bi + right]:
        right += 1
    return ai - left, bi - left, right + left


def audit(candidate: Path, baseline: Path, allow: list[str]) -> dict:
    cand = load_entries(candidate)
    base = load_entries(baseline)
    base_index: dict[tuple[str, ...], list[tuple[Entry, int]]] = {}
    for e in base:
        for sh, pos in e.shingles.items():
            base_index.setdefault(sh, []).append((e, pos))

    matches = []
    seen: set[tuple[str, str, int, int]] = set()
    for ce in cand:
        for sh, ci in ce.shingles.items():
            hits = base_index.get(sh)
            if not hits:
                continue
            text = " ".join(sh)
            if allowed(text, allow):
                continue
            for be, bi in hits:
                if be.kind != ce.kind:
                    continue
                # Only start at the left edge of a maximal equal run; this
                # collapses many overlapping shingles into one report row.
                if ci > 0 and bi > 0 and ce.tokens[ci - 1] == be.tokens[bi - 1]:
                    continue
                sa, sb, length = extend_run(ce.tokens, be.tokens, ci, bi, len(sh))
                key = (ce.path, be.path, sa, sb)
                if key in seen:
                    continue
                seen.add(key)
                matches.append(
                    {
                        "kind": ce.kind,
                        "candidate_file": ce.path,
                        "baseline_file": be.path,
                        "candidate_token": ci,
                        "baseline_token": bi,
                        "longest_run_tokens": length,
                        "excerpt": " ".join(ce.tokens[sa : sa + min(length, 60)]),
                    }
                )

    matches.sort(key=lambda m: (-m["longest_run_tokens"], m["candidate_file"]))
    return {
        "candidate": str(candidate),
        "baseline": str(baseline),
        "thresholds": {"code_tokens": CODE_N, "prose_tokens": PROSE_N},
        "allowlist_entries": len(allow),
        "match_count": len(matches),
        "matches": matches[:500],
        "truncated": len(matches) > 500,
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--self", dest="candidate", required=True)
    ap.add_argument("--other", dest="baseline", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--allowlist", default=None)
    args = ap.parse_args()

    candidate = Path(args.candidate).resolve()
    baseline = Path(args.baseline).resolve()
    if not candidate.is_dir() or not baseline.is_dir():
        print("error: candidate and baseline must be directories", file=sys.stderr)
        return 2

    allow_path = Path(args.allowlist) if args.allowlist else Path(__file__).with_name("audit_allowlist.txt")
    report = audit(candidate, baseline, read_allowlist(allow_path))

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    print(
        f"{report['match_count']} match(es); "
        f"candidate={candidate} baseline={baseline}"
    )
    for m in report["matches"][:10]:
        print(
            f"  {m['kind']} {m['candidate_file']}:{m['candidate_token']} "
            f"<-> {m['baseline_file']}:{m['baseline_token']} "
            f"run={m['longest_run_tokens']}"
        )
    return 0 if report["match_count"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
