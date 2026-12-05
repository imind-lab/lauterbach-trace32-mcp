#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Generate THIRD_PARTY_NOTICES.md from Cargo metadata and registry license files.

The project itself is Apache-2.0. This script records the license expression of
every resolved dependency, reproduces the copyright lines shipped with each
crate, and includes the full text of the non-Apache licenses in use. It reads
only local files and does not modify dependencies.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD_PARTY_NOTICES.md"
ROOT_PACKAGE = "lauterbach-trace32-mcp"

LICENSE_FILE_RE = re.compile(
    r"^(?:license|licence|copying|copyright|unlicense|notice|authors)(?:[.\-_].*)?$",
    re.IGNORECASE,
)
COPYRIGHT_RE = re.compile(r"^\s*(?:[#*/-]\s*)?copyright\b", re.IGNORECASE)


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def license_files(directory: Path) -> list[Path]:
    """Return top-level license-like files, sorted by name."""
    if not directory.is_dir():
        return []
    return [
        entry
        for entry in sorted(directory.iterdir(), key=lambda item: item.name.lower())
        if entry.is_file() and LICENSE_FILE_RE.match(entry.name)
    ]


def is_copyright_notice(line: str) -> bool:
    """Accept real copyright notices and reject license boilerplate."""
    if not COPYRIGHT_RE.match(line):
        return False
    normalized = line.strip().lstrip("#*/- ").strip().lower()
    if normalized in {
        "copyright",
        "copyright notice",
        "copyright and permission notice",
    }:
        return False
    if (
        "[yyyy]" in normalized
        or "{yyyy}" in normalized
        or "[name of copyright owner]" in normalized
        or "{name of copyright owner}" in normalized
    ):
        return False
    # A real notice carries a year, (c), or the copyright sign. This rejects
    # Apache-2.0 definitions such as "copyright notice that is included...".
    return re.search(r"\b(19|20)\d{2}\b|\(c\)|©", normalized) is not None


def copyright_lines(package: dict) -> list[str]:
    directory = Path(package["manifest_path"]).parent
    notices: list[str] = []
    for path in license_files(directory):
        for line in read_text(path).splitlines():
            if is_copyright_notice(line):
                notice = line.strip().lstrip("#*/- ").strip()
                if notice not in notices:
                    notices.append(notice)
    return notices


def find_license_file(packages: list[dict], names: tuple[str, ...]) -> Path | None:
    """Find a top-level license file by exact name, then case-insensitively."""
    for package in packages:
        directory = Path(package["manifest_path"]).parent
        if not directory.is_dir():
            continue
        for name in names:
            candidate = directory / name
            if candidate.is_file():
                return candidate
    wanted = {name.lower() for name in names}
    for package in packages:
        directory = Path(package["manifest_path"]).parent
        if not directory.is_dir():
            continue
        for entry in sorted(directory.iterdir(), key=lambda item: item.name.lower()):
            if entry.is_file() and entry.name.lower() in wanted:
                return entry
    return None


def load_metadata() -> dict:
    completed = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(completed.stdout)


def license_expression(package: dict) -> str:
    expression = package.get("license")
    if expression:
        return expression
    license_file = package.get("license_file")
    if license_file:
        return f"LicenseRef({license_file})"
    return "UNKNOWN"


def main() -> int:
    try:
        metadata = load_metadata()
    except (OSError, subprocess.CalledProcessError, json.JSONDecodeError) as error:
        print(f"error: cannot read cargo metadata: {error}", file=sys.stderr)
        return 1

    root = next(
        (
            package
            for package in metadata["packages"]
            if package["name"] == ROOT_PACKAGE and package.get("source") is None
        ),
        None,
    )
    if root is None:
        print(f"error: package '{ROOT_PACKAGE}' not found in cargo metadata", file=sys.stderr)
        return 1

    packages = sorted(
        (package for package in metadata["packages"] if package["id"] != root["id"]),
        key=lambda package: (package["name"].lower(), package["version"]),
    )
    missing = [
        package
        for package in packages
        if not package.get("license") and not package.get("license_file")
    ]
    if missing:
        names = ", ".join(f"{package['name']} {package['version']}" for package in missing)
        print(f"error: missing license metadata: {names}", file=sys.stderr)
        return 1

    mit_path = find_license_file(
        packages, ("LICENSE-MIT", "LICENSE-MIT.md", "LICENSE-MIT.txt")
    )
    unicode_path = find_license_file(packages, ("LICENSE-UNICODE",))
    zlib_path = find_license_file(packages, ("LICENSE-ZLIB.md", "LICENSE-ZLIB"))
    unlicense_path = find_license_file(packages, ("UNLICENSE", "UNLICENSE.txt"))
    if (
        mit_path is None
        or unicode_path is None
        or zlib_path is None
        or unlicense_path is None
    ):
        print(
            "error: cannot locate the standard MIT, Unicode-3.0, Zlib, or "
            "Unlicense text in the local Cargo registry",
            file=sys.stderr,
        )
        return 1

    mit_text = read_text(mit_path)
    permission = re.search(r"(?im)^\s*Permission is hereby granted, free of charge,.*$", mit_text)
    if permission is not None:
        mit_text = mit_text[permission.start() :].lstrip()

    lines: list[str] = [
        "# Third-Party Notices",
        "",
        "This project is licensed under the Apache License, Version 2.0 (see",
        "[`LICENSE`](LICENSE)). It depends on the third-party crates listed below;",
        "each crate remains under its own license.",
        "",
        "This file is generated by",
        "[`scripts/generate_third_party_notices.py`](scripts/generate_third_party_notices.py)",
        "from `Cargo.lock` and the license files shipped in the local Cargo registry.",
        "Regenerate it after dependency changes.",
        "",
        "The list covers normal, build, dev, and target-specific dependencies resolved",
        "in `Cargo.lock`. For crates that offer multiple alternatives, this project",
        "relies on the MIT or Apache-2.0 option; the LGPL-2.1-or-later option of",
        "`r-efi` and the LLVM-exception option of `wasi` are not selected.",
        "",
        "## Packages",
        "",
        "| Package | Version | License |",
        "|---|---|---|",
    ]
    for package in packages:
        expression = license_expression(package)
        lines.append(f"| `{package['name']}` | {package['version']} | {expression} |")

    lines.extend(
        [
            "",
            "## Copyright notices",
            "",
            "The following copyright notices are reproduced from the corresponding",
            "crate packages. Where a crate's license files contain no separate",
            "copyright line, the authors field from its Cargo metadata is reproduced",
            "instead.",
            "",
        ]
    )
    for package in packages:
        lines.append(f"### `{package['name']}` {package['version']}")
        lines.append("")
        notices = copyright_lines(package)
        if notices:
            lines.extend(f"- {notice}" for notice in notices)
        else:
            authors = package.get("authors") or []
            if authors:
                rendered = ", ".join(f"`{author}`" for author in authors)
                lines.append(
                    "- Authors from crate metadata (no copyright line in license "
                    f"files): {rendered}."
                )
            else:
                lines.append(
                    "- No copyright line or authors field is shipped with the "
                    "crate package; see the crate metadata on crates.io."
                )
        lines.append("")

    lines.extend(
        [
            "## License texts",
            "",
            "### Apache-2.0",
            "",
            "The Apache License, Version 2.0 text is reproduced in [`LICENSE`](LICENSE).",
            "",
            "### MIT",
            "",
            "~~~text",
            mit_text.rstrip(),
            "~~~",
            "",
            "### Unicode-3.0",
            "",
            "~~~text",
            read_text(unicode_path).lstrip().rstrip(),
            "~~~",
            "",
            "### Zlib",
            "",
            "~~~text",
            read_text(zlib_path).lstrip().rstrip(),
            "~~~",
            "",
            "### Unlicense",
            "",
            "~~~text",
            read_text(unlicense_path).lstrip().rstrip(),
            "~~~",
            "",
        ]
    )

    OUTPUT.write_text("\n".join(lines), encoding="utf-8")
    print(f"wrote {OUTPUT.relative_to(ROOT)} ({len(packages)} packages)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
