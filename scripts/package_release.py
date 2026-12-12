#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Package release artifacts for lauterbach-trace32-mcp.

The single source of truth for the version is `[package] version` in
`Cargo.toml`; release tags are `v<version>` and asset names carry `<version>`
without the leading `v`.

Modes:

    # Package one target (archive + matching .sha256, --out defaults to dist)
    python3 scripts/package_release.py --version 0.1.0 \
      --target aarch64-apple-darwin \
      --binary target/aarch64-apple-darwin/release/lauterbach-trace32-mcp --out dist

    # Print the CHANGELOG section for a version (without its heading)
    python3 scripts/package_release.py --version 0.1.0 --notes

    # Verify that a release tag equals v<Cargo.toml version>
    python3 scripts/package_release.py --check-version v0.1.0

    # Offline self-test of the packaging contract
    python3 scripts/package_release.py --self-test

Each archive holds exactly five members at its root (no top-level directory):
the binary (`lauterbach-trace32-mcp.exe` on Windows), `LICENSE`, `NOTICE`,
`README.md` and `CHANGELOG.md`. Next to the archive the script writes
`<asset>.sha256` containing `<sha256-hex>  <asset-filename>\\n` (two spaces and
a single trailing newline).

Only the Python standard library is used; the script performs no network
access and reads no secrets.
"""

from __future__ import annotations

import argparse
import hashlib
import re
import sys
import tarfile
import tempfile
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import NoReturn

# Repository root: the directory that contains this script's parent.
ROOT = Path(__file__).resolve().parent.parent

BIN_NAME = "lauterbach-trace32-mcp"
TARGETS = {
    "aarch64-apple-darwin": "tar.gz",
    "x86_64-unknown-linux-musl": "tar.gz",
    "x86_64-pc-windows-gnu": "zip",
}
REQUIRED_DOCS = ("LICENSE", "NOTICE", "README.md", "CHANGELOG.md")

PACKAGE_SECTION_RE = re.compile(r"^\[package\]\s*(?:#.*)?$", re.MULTILINE)
SECTION_RE = re.compile(r"^\[", re.MULTILINE)
VERSION_RE = re.compile(r'^\s*version\s*=\s*"([^"]+)"', re.MULTILINE)
# Keep a Changelog link-reference definition, e.g. `[0.1.0]: https://...`.
LINK_REFERENCE_RE = re.compile(r"^\[[^\]]+\]:\s+\S+")


def _unknown_target_error(target: str) -> ValueError:
    """Return the ValueError reported for an unknown target triple."""
    return ValueError(
        f"unknown target {target!r}; expected one of: {', '.join(sorted(TARGETS))}"
    )


def asset_stem(version: str, target: str) -> str:
    """Return `BIN_NAME-v<version>-<target>` for a known target.

    The version must be non-empty and must not carry the leading `v` of the
    release tag; the target must be one of `TARGETS`.
    """
    if not version:
        raise ValueError("version must not be empty")
    if version.startswith("v"):
        raise ValueError(f"version must not start with 'v': {version!r}")
    if target not in TARGETS:
        raise _unknown_target_error(target)
    return f"{BIN_NAME}-v{version}-{target}"


def archive_format(target: str) -> str:
    """Return the archive format frozen for `target` (`tar.gz` or `zip`)."""
    try:
        return TARGETS[target]
    except KeyError:
        raise _unknown_target_error(target) from None


def binary_name(target: str) -> str:
    """Return the binary file name stored in the archive for `target`."""
    archive_format(target)  # reject unknown targets
    if target == "x86_64-pc-windows-gnu":
        return f"{BIN_NAME}.exe"
    return BIN_NAME


def collect_members(
    binary: Path, repo_root: Path, target: str
) -> list[tuple[Path, str]]:
    """Validate the archive inputs and return `(source, arcname)` pairs.

    The binary must exist and its basename must equal `binary_name(target)`,
    which keeps a wrongly built artifact from being packaged under a platform's
    name. The four documents must exist in `repo_root`. All members sit at the
    archive root; there is no top-level directory.
    """
    expected = binary_name(target)
    binary = Path(binary)
    if not binary.is_file():
        raise ValueError(f"binary does not exist or is not a file: {binary}")
    if binary.name != expected:
        raise ValueError(
            f"binary name {binary.name!r} does not match target {target!r} "
            f"(expected {expected!r})"
        )
    members = [(binary, expected)]
    for doc in REQUIRED_DOCS:
        source = Path(repo_root) / doc
        if not source.is_file():
            raise ValueError(f"required document is missing: {source}")
        members.append((source, doc))
    return members


def sha256_file(path: Path) -> str:
    """Return the lowercase hex SHA-256 digest of `path`."""
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _strip_trailing_link_references(lines: list[str]) -> list[str]:
    """Drop trailing blank lines and link-reference definitions.

    A section that runs to EOF would otherwise absorb a trailing
    Keep-a-Changelog reference block such as `[0.1.0]: https://example.test`.
    """
    end = len(lines)
    while end > 0:
        line = lines[end - 1]
        if line.strip() and not LINK_REFERENCE_RE.match(line):
            break
        end -= 1
    return lines[:end]


def extract_notes(changelog_text: str, version: str) -> str:
    """Return the body of the `## [<version>]` section, without its heading."""
    header = f"## [{version}]"
    lines = changelog_text.splitlines()
    start = next(
        (index for index, line in enumerate(lines) if line.startswith(header)),
        None,
    )
    if start is None:
        raise ValueError(
            f"CHANGELOG.md has no section for version {version!r} "
            f"(expected a line starting with {header!r})"
        )
    body: list[str] = []
    for line in lines[start + 1 :]:
        if line.startswith("## ["):
            break
        body.append(line)
    return "\n".join(_strip_trailing_link_references(body)).strip()


def read_cargo_version(cargo_toml: Path) -> str:
    """Return `version` from the `[package]` section of `cargo_toml`."""
    try:
        text = Path(cargo_toml).read_text(encoding="utf-8")
    except OSError as error:
        raise ValueError(f"cannot read {cargo_toml}: {error}") from error
    match = PACKAGE_SECTION_RE.search(text)
    if match is None:
        raise ValueError(f"{cargo_toml} has no [package] section")
    rest = text[match.end() :]
    next_section = SECTION_RE.search(rest)
    section = rest[: next_section.start()] if next_section else rest
    version_match = VERSION_RE.search(section)
    if version_match is None:
        raise ValueError(f"{cargo_toml} [package] section has no version")
    return version_match.group(1)


def check_version(tag: str, cargo_toml: Path) -> None:
    """Require `tag` to be exactly `v<Cargo.toml version>`."""
    version = read_cargo_version(cargo_toml)
    expected = f"v{version}"
    if tag != expected:
        raise ValueError(
            f"tag {tag!r} does not match Cargo.toml version {version!r} "
            f"(expected {expected!r})"
        )


def package(
    version: str,
    target: str,
    binary: Path,
    out_dir: Path = Path("dist"),
    *,
    repo_root: Path | None = None,
) -> tuple[Path, Path]:
    """Write the archive and its `.sha256` file; return both paths.

    `out_dir` defaults to `dist`. `repo_root` defaults to the repository root
    and exists so the self-test can package against a temporary fake
    repository. Every validation runs before the archive is created.
    """
    stem = asset_stem(version, target)
    fmt = archive_format(target)
    members = collect_members(Path(binary), ROOT if repo_root is None else repo_root, target)

    out_dir = Path(out_dir)
    archive = out_dir / f"{stem}.{fmt}"
    out_dir.mkdir(parents=True, exist_ok=True)

    if fmt == "zip":
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as bundle:
            for source, arcname in members:
                bundle.write(source, arcname=arcname)
    else:
        # archive_format() is closed over TARGETS: the other format is tar.gz.
        with tarfile.open(archive, "w:gz") as bundle:
            for source, arcname in members:
                bundle.add(source, arcname=arcname)

    checksum = archive.with_name(f"{archive.name}.sha256")
    digest = sha256_file(archive)
    with checksum.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(f"{digest}  {archive.name}\n")
    return archive, checksum


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def _expect_value_error(action: Callable[[], object], description: str) -> None:
    try:
        action()
    except ValueError:
        return
    raise AssertionError(f"{description}: expected ValueError")


def self_test() -> None:
    """Exercise naming, members, checksums, notes and version checks offline."""
    with tempfile.TemporaryDirectory(prefix="lauterbach-trace32-mcp-self-test-") as tmp:
        repo = Path(tmp) / "repo"
        repo.mkdir()
        (repo / "Cargo.toml").write_text(
            '[package]\nname = "fake"\nversion = "0.1.0"\n\n'
            '[dependencies.fake]\nversion = "9.9.9"\n',
            encoding="utf-8",
        )
        docs = {
            "LICENSE": "Apache License 2.0\n",
            "NOTICE": "NOTICE\n",
            "README.md": "# Fake README\n",
            "CHANGELOG.md": (
                "# Changelog\n"
                "\n"
                "## [0.1.0] - 2026-12-13\n"
                "\n"
                "### Added\n"
                "- one\n"
                "\n"
                "## [Unreleased]\n"
            ),
        }
        for name, text in docs.items():
            (repo / name).write_text(text, encoding="utf-8")

        cargo_toml = repo / "Cargo.toml"
        changelog = (repo / "CHANGELOG.md").read_text(encoding="utf-8")

        # Version scanning is scoped to [package]: the dependencies section
        # carries a different version on purpose.
        _require(
            read_cargo_version(cargo_toml) == "0.1.0",
            "read_cargo_version must read the [package] version",
        )
        _require(
            extract_notes(changelog, "0.1.0") == "### Added\n- one",
            "extract_notes must return the section body without the heading",
        )
        _require(
            extract_notes(
                "# Changelog\n\n## [0.2.0] - 2026-12-14\n\n### Fixed\n- two\n\n"
                "[0.2.0]: https://example.test\n",
                "0.2.0",
            )
            == "### Fixed\n- two",
            "extract_notes must exclude a trailing link-reference block",
        )
        _expect_value_error(
            lambda: extract_notes(changelog, "9.9.9"),
            "extract_notes with a missing version",
        )
        check_version("v0.1.0", cargo_toml)
        _expect_value_error(
            lambda: check_version("v0.1.1", cargo_toml),
            "check_version with a mismatched tag",
        )
        _expect_value_error(
            lambda: check_version("0.1.0", cargo_toml),
            "check_version with an unprefixed tag",
        )

        # Frozen expectations written as literals: a change to TARGETS,
        # REQUIRED_DOCS or binary_name() must fail the self-test instead of
        # silently redefining what "correct" means.
        expected_artifacts = {
            "aarch64-apple-darwin": (
                "lauterbach-trace32-mcp-v0.1.0-aarch64-apple-darwin.tar.gz",
                {
                    "lauterbach-trace32-mcp",
                    "LICENSE",
                    "NOTICE",
                    "README.md",
                    "CHANGELOG.md",
                },
            ),
            "x86_64-unknown-linux-musl": (
                "lauterbach-trace32-mcp-v0.1.0-x86_64-unknown-linux-musl.tar.gz",
                {
                    "lauterbach-trace32-mcp",
                    "LICENSE",
                    "NOTICE",
                    "README.md",
                    "CHANGELOG.md",
                },
            ),
            "x86_64-pc-windows-gnu": (
                "lauterbach-trace32-mcp-v0.1.0-x86_64-pc-windows-gnu.zip",
                {
                    "lauterbach-trace32-mcp.exe",
                    "LICENSE",
                    "NOTICE",
                    "README.md",
                    "CHANGELOG.md",
                },
            ),
        }
        _require(
            set(TARGETS) == set(expected_artifacts),
            f"TARGETS must stay the three frozen targets, got {sorted(TARGETS)}",
        )

        binaries: dict[str, Path] = {}
        for target, (expected_name, expected_members) in expected_artifacts.items():
            binary = repo / "bin" / target / binary_name(target)
            binary.parent.mkdir(parents=True)
            binary.write_bytes(f"fake binary for {target}\n".encode("utf-8"))
            binaries[target] = binary

            out_dir = repo / "dist" / target
            archive, checksum = package(
                "0.1.0", target, binary, out_dir, repo_root=repo
            )
            _require(
                archive.name == expected_name,
                f"{target}: archive name {archive.name!r} != {expected_name!r}",
            )
            _require(
                checksum.name == f"{expected_name}.sha256",
                f"{target}: checksum name {checksum.name!r}",
            )

            if expected_name.endswith(".zip"):
                with zipfile.ZipFile(archive) as bundle:
                    names = bundle.namelist()
            else:
                with tarfile.open(archive) as bundle:
                    names = bundle.getnames()
            _require(
                len(names) == 5,
                f"{target}: expected exactly five members, got {names!r}",
            )
            _require(
                set(names) == expected_members,
                f"{target}: unexpected archive members {names!r}",
            )
            _require(
                all("/" not in name for name in names),
                f"{target}: archive members must sit at the root: {names!r}",
            )

            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            _require(
                sha256_file(archive) == digest,
                f"{target}: sha256_file disagrees with hashlib",
            )
            expected_checksum = f"{digest}  {archive.name}\n"
            _require(
                checksum.read_bytes() == expected_checksum.encode("utf-8"),
                f"{target}: checksum text does not match '<hex>  <asset>\\n'",
            )

        macos_binary = binaries["aarch64-apple-darwin"]
        member_names = [
            arcname
            for _, arcname in collect_members(macos_binary, repo, "aarch64-apple-darwin")
        ]
        _require(
            member_names == [BIN_NAME, *REQUIRED_DOCS],
            "collect_members must return the binary and the four documents, "
            f"got {member_names!r}",
        )

        error_out = repo / "dist" / "errors"
        _expect_value_error(
            lambda: asset_stem("", "aarch64-apple-darwin"),
            "asset_stem with an empty version",
        )
        _expect_value_error(
            lambda: asset_stem("v0.1.0", "aarch64-apple-darwin"),
            "asset_stem with a v-prefixed version",
        )
        _expect_value_error(
            lambda: archive_format("riscv64-unknown-linux-gnu"),
            "archive_format with an unknown target",
        )
        _expect_value_error(
            lambda: binary_name("riscv64-unknown-linux-gnu"),
            "binary_name with an unknown target",
        )
        _expect_value_error(
            lambda: collect_members(macos_binary, repo / "empty", "aarch64-apple-darwin"),
            "collect_members without the required documents",
        )
        _expect_value_error(
            lambda: package(
                "0.1.0",
                "aarch64-apple-darwin",
                repo / "bin" / "missing" / BIN_NAME,
                error_out,
                repo_root=repo,
            ),
            "package with a missing binary",
        )
        _expect_value_error(
            lambda: package(
                "0.1.0",
                "riscv64-unknown-linux-gnu",
                macos_binary,
                error_out,
                repo_root=repo,
            ),
            "package with an unknown target",
        )
        _expect_value_error(
            lambda: package(
                "", "aarch64-apple-darwin", macos_binary, error_out, repo_root=repo
            ),
            "package with an empty version",
        )
        _expect_value_error(
            lambda: package(
                "v0.1.0", "aarch64-apple-darwin", macos_binary, error_out, repo_root=repo
            ),
            "package with a v-prefixed version",
        )
        _expect_value_error(
            lambda: package(
                "0.1.0",
                "x86_64-pc-windows-gnu",
                macos_binary,
                error_out,
                repo_root=repo,
            ),
            "package with a binary name that does not match the target",
        )
        _require(
            not error_out.exists(),
            "failed packages must not create the output directory",
        )

    print("self-test OK")


class ReleaseArgumentParser(argparse.ArgumentParser):
    """Argparse parser whose usage errors exit 1 like the rest of the CLI."""

    def error(self, message: str) -> NoReturn:
        self.print_usage(sys.stderr)
        raise SystemExit(f"{self.prog}: error: {message}")


def build_parser() -> argparse.ArgumentParser:
    parser = ReleaseArgumentParser(
        prog="package_release.py",
        description=(
            "Package release assets, render CHANGELOG release notes, and "
            "verify release tags against Cargo.toml."
        ),
    )
    parser.add_argument(
        "--version",
        help="release version without the leading 'v' (e.g. 0.1.0)",
    )
    parser.add_argument(
        "--target",
        help="Rust target triple (one of: " + ", ".join(sorted(TARGETS)) + ")",
    )
    parser.add_argument(
        "--binary",
        type=Path,
        help="path to the release binary built for --target",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("dist"),
        help="output directory (default: dist)",
    )
    parser.add_argument(
        "--notes",
        action="store_true",
        help="print the CHANGELOG section for --version",
    )
    parser.add_argument(
        "--check-version",
        metavar="TAG",
        help="verify TAG equals v<Cargo.toml version>",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run the offline packaging self-test",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.self_test:
            if (
                args.version is not None
                or args.target is not None
                or args.binary is not None
                or args.notes
                or args.check_version is not None
            ):
                raise ValueError("--self-test cannot be combined with other modes")
            try:
                self_test()
            except AssertionError as error:
                # Internal contract failures are reported distinctly from
                # command-line user errors (which print `error: ...` below).
                print(f"self-test failed: {error}", file=sys.stderr)
                return 1
        elif args.check_version is not None:
            if (
                args.version is not None
                or args.target is not None
                or args.binary is not None
                or args.notes
            ):
                raise ValueError("--check-version cannot be combined with other options")
            check_version(args.check_version, ROOT / "Cargo.toml")
        elif args.notes:
            if args.version is None:
                raise ValueError("--notes requires --version")
            if args.target is not None or args.binary is not None:
                raise ValueError("--notes cannot be combined with --target or --binary")
            changelog = ROOT / "CHANGELOG.md"
            print(extract_notes(changelog.read_text(encoding="utf-8"), args.version))
        else:
            missing = [
                option
                for option, value in (
                    ("--version", args.version),
                    ("--target", args.target),
                    ("--binary", args.binary),
                )
                if value is None
            ]
            if missing:
                raise ValueError(
                    f"packaging requires {', '.join(missing)} "
                    "(or use --notes, --check-version, or --self-test)"
                )
            archive, checksum = package(args.version, args.target, args.binary, args.out)
            print(archive)
            print(checksum)
    except (ValueError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
