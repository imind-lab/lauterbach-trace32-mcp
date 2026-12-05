#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Check dependency license expressions against this project's allowlist.

This is a dependency-free alternative to `cargo deny check licenses`. It reads
`cargo metadata --locked`, parses each package's SPDX license expression (the
legacy `MIT/Apache-2.0` form is normalized), and fails when a package has no
license metadata or no allowed alternative.

Run from anywhere in the repository:

    python3 scripts/check_licenses.py
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ROOT_PACKAGE = "lauterbach-trace32-mcp"

# Licenses compatible with this Apache-2.0 project. Keep this list in sync
# with deny.toml and THIRD_PARTY_NOTICES.md.
ALLOWED = {
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "CC0-1.0",
    "ISC",
    "MIT",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
}
ALLOWED_EXCEPTIONS = {"LLVM-exception"}

TOKEN_RE = re.compile(r"\(|\)|\bAND\b|\bOR\b|\bWITH\b|[A-Za-z0-9.+-]+")

Alternative = frozenset[str]


class ExpressionParser:
    """Small recursive-descent parser for the SPDX AND/OR/WITH grammar."""

    def __init__(self, expression: str) -> None:
        # `MIT/Apache-2.0` is a legacy spelling of `MIT OR Apache-2.0`.
        normalized = expression.replace("/", " OR ")
        self.tokens = TOKEN_RE.findall(normalized)
        self.index = 0

    def peek(self) -> str | None:
        return self.tokens[self.index] if self.index < len(self.tokens) else None

    def take(self) -> str:
        token = self.peek()
        if token is None:
            raise ValueError("unexpected end of license expression")
        self.index += 1
        return token

    def parse(self) -> set[Alternative]:
        alternatives = self.parse_or()
        if self.peek() is not None:
            raise ValueError(f"unexpected token {self.peek()!r}")
        return alternatives

    def parse_or(self) -> set[Alternative]:
        alternatives = self.parse_and()
        while self.peek() == "OR":
            self.take()
            alternatives |= self.parse_and()
        return alternatives

    def parse_and(self) -> set[Alternative]:
        terms = self.parse_atom()
        while self.peek() == "AND":
            self.take()
            right = self.parse_atom()
            terms = {left | item for left in terms for item in right}
        return terms

    def parse_atom(self) -> set[Alternative]:
        token = self.take()
        if token == "(":
            result = self.parse_or()
            if self.take() != ")":
                raise ValueError("missing closing parenthesis")
            return result
        if self.peek() == "WITH":
            self.take()
            exception = self.take()
            return {frozenset({f"{token} WITH {exception}"})}
        return {frozenset({token})}


def alternative_is_allowed(alternative: Alternative) -> bool:
    for item in alternative:
        if " WITH " in item:
            base, exception = item.split(" WITH ", 1)
            if base not in ALLOWED or exception not in ALLOWED_EXCEPTIONS:
                return False
        elif item not in ALLOWED:
            return False
    return True


def main() -> int:
    try:
        completed = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        )
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"error: cannot read cargo metadata: {error}", file=sys.stderr)
        return 1

    metadata = json.loads(completed.stdout)
    root = next(
        (
            package
            for package in metadata["packages"]
            if package["name"] == ROOT_PACKAGE and package.get("source") is None
        ),
        None,
    )
    if root is None:
        print(f"error: package '{ROOT_PACKAGE}' not found", file=sys.stderr)
        return 1

    packages = [
        package for package in metadata["packages"] if package["id"] != root["id"]
    ]
    failures: list[str] = []
    for package in sorted(packages, key=lambda item: (item["name"].lower(), item["version"])):
        label = f"{package['name']} {package['version']}"
        expression = package.get("license")
        if not expression:
            if package.get("license_file"):
                failures.append(f"{label}: license-file requires manual review")
            else:
                failures.append(f"{label}: missing license metadata")
            continue
        try:
            alternatives = ExpressionParser(expression).parse()
        except ValueError as error:
            failures.append(f"{label}: cannot parse '{expression}': {error}")
            continue
        if not any(alternative_is_allowed(alternative) for alternative in alternatives):
            failures.append(f"{label}: '{expression}' has no allowed alternative")

    if failures:
        print(f"license check failed for {len(failures)} package(s):", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1

    print(f"license check passed for {len(packages)} dependencies")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
