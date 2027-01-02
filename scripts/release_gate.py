#!/usr/bin/env python3
"""Pre-publication gates for the Desktop auto-update channel.

Stdlib only, no network: the release workflow runs these on the exact bytes that
are about to be published, so a manifest or artifact that fails here never
reaches a client. Signature verification stays in the client's own Rust code
(`desktop/crates/app/src/updater/manifest.rs`); this module checks everything
around it - completeness, digests, sizes, and that every URL belongs to this
repository and tag.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys

DOWNLOAD_PATH = "releases/download"
TAG_PATH = "releases/tag"
MAX_SIGNATURE_BYTES = 256
SCHEMA_VERSION = 1

HEX64 = re.compile(r"^[0-9a-f]{64}$")
REPOSITORY = re.compile(r"^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$")
SAFE_FILE_NAME = re.compile(r"^[A-Za-z0-9._+-]+$")


class GateError(Exception):
    pass


def _github_prefix(repository: str) -> str:
    if not REPOSITORY.match(repository):
        raise GateError(f"repository must be 'owner/name', got {repository!r}")
    return f"https://github.com/{repository}/"


def _download_filename(url: str, prefix: str, version: str, label: str) -> str:
    head = f"{prefix}{DOWNLOAD_PATH}/desktop-v{version}/"
    if not url.startswith(head):
        raise GateError(f"{label}: url must start with {head}, got {url}")
    filename = url[len(head):]
    if not SAFE_FILE_NAME.match(filename):
        raise GateError(f"{label}: unusable file name in url: {url}")
    return filename


def _check_tag_url(url: str, prefix: str, version: str, label: str) -> None:
    expected = f"{prefix}{TAG_PATH}/desktop-v{version}"
    if url != expected:
        raise GateError(f"{label}: url must be {expected}, got {url}")


def _entry_rows(manifest: dict, prefix: str, version: str) -> list[tuple[str, dict, str]]:
    """(label, entry, filename) for every downloadable entry, runtime DLL included."""
    packages = manifest.get("packages")
    if not isinstance(packages, list) or not packages:
        raise GateError("manifest has no 'packages' list")
    rows = []
    for index, package in enumerate(packages):
        if not isinstance(package, dict):
            raise GateError(f"packages[{index}] is not an object")
        label = f"{package.get('platform')}/{package.get('package_type')}#{index}"
        url = package.get("url")
        if not isinstance(url, str) or not url:
            raise GateError(f"{label}: missing 'url'")
        rows.append((label, package, _download_filename(url, prefix, version, label)))
        runtime = package.get("runtime_dll")
        if runtime is not None:
            if not isinstance(runtime, dict):
                raise GateError(f"{label}: 'runtime_dll' is not an object")
            runtime_label = f"{label} runtime_dll"
            dll_url = runtime.get("url")
            if not isinstance(dll_url, str) or not dll_url:
                raise GateError(f"{runtime_label}: missing 'url'")
            rows.append(
                (
                    runtime_label,
                    runtime,
                    _download_filename(dll_url, prefix, version, runtime_label),
                )
            )
    return rows


def _check_entry_fields(label: str, entry: dict) -> None:
    for field in ("platform", "arch", "package_type", "url", "sha256"):
        value = entry.get(field)
        if not isinstance(value, str) or not value:
            raise GateError(f"{label}: '{field}' must be a non-empty string")
    if not HEX64.match(entry["sha256"]):
        raise GateError(f"{label}: 'sha256' is not 64 lowercase hex chars: {entry['sha256']}")
    size = entry.get("size_bytes")
    if isinstance(size, bool) or not isinstance(size, int) or size <= 0:
        raise GateError(f"{label}: 'size_bytes' must be a positive integer, got {size!r}")


def _sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def command_payload(args: argparse.Namespace) -> None:
    if os.environ.get("ALLOW_PARTIAL_MANIFEST") == "1":
        raise GateError("ALLOW_PARTIAL_MANIFEST=1 must never reach the publication gate")

    manifest_path = os.path.join(args.bin_dir, args.manifest)
    signature_path = f"{manifest_path}.sig"
    with open(manifest_path, "rb") as handle:
        raw = handle.read()
    try:
        manifest = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise GateError(f"{manifest_path}: not readable JSON: {exc}")
    if not isinstance(manifest, dict):
        raise GateError(f"{manifest_path}: top level is not an object")

    prefix = _github_prefix(args.repository)
    if manifest.get("schema_version") != SCHEMA_VERSION:
        raise GateError(f"manifest schema_version {manifest.get('schema_version')!r} != {SCHEMA_VERSION}")
    if manifest.get("version") != args.version:
        raise GateError(f"manifest version {manifest.get('version')!r} != tag version {args.version!r}")
    notes = manifest.get("release_notes_url")
    if not isinstance(notes, str) or not notes:
        raise GateError("manifest 'release_notes_url' must be a non-empty string")
    _check_tag_url(notes, prefix, args.version, "release_notes_url")

    seen_files: dict[str, str] = {}
    seen_kinds: set[str] = set()
    for label, entry, filename in _entry_rows(manifest, prefix, args.version):
        _check_entry_fields(label, entry)
        owner = seen_files.setdefault(filename, label)
        if owner != label:
            raise GateError(f"{label}: file {filename} is listed twice (also by {owner})")
        kind = f"{entry['platform']}/{entry['package_type']}"
        if kind in seen_kinds:
            raise GateError(f"{label}: duplicate {kind} package in manifest")
        seen_kinds.add(kind)

        path = os.path.join(args.bin_dir, filename)
        if not os.path.isfile(path):
            raise GateError(f"{label}: staged file missing: {path}")
        size = os.path.getsize(path)
        if size != entry["size_bytes"]:
            raise GateError(
                f"{label}: size mismatch for {filename}: staged={size} manifest={entry['size_bytes']}"
            )
        digest = _sha256_file(path)
        if digest != entry["sha256"]:
            raise GateError(f"{label}: sha256 mismatch for {filename}: staged={digest} manifest={entry['sha256']}")

    for required in args.require:
        if required not in seen_kinds:
            raise GateError(f"manifest is missing the required package {required}")

    if not os.path.isfile(signature_path):
        raise GateError(f"detached signature missing: {signature_path}")
    signature_size = os.path.getsize(signature_path)
    if signature_size == 0:
        raise GateError(f"detached signature is empty: {signature_path}")
    if signature_size > MAX_SIGNATURE_BYTES:
        raise GateError(
            f"detached signature is {signature_size} bytes, more than {MAX_SIGNATURE_BYTES}: {signature_path}"
        )

    listed = set(seen_files) | {args.manifest, f"{args.manifest}.sig", *args.allow_unlisted}
    extra = sorted(
        name
        for name in os.listdir(args.bin_dir)
        if os.path.isfile(os.path.join(args.bin_dir, name)) and name not in listed
    )
    if extra:
        raise GateError(f"unaccounted files in {args.bin_dir} would be published unverified: {', '.join(extra)}")

    print(f"payload gate: {len(seen_files)} manifest entries verified against {args.bin_dir}")


def _draft_assets(release: object) -> list:
    if not isinstance(release, dict):
        raise GateError("draft release document is not an object")
    if release.get("draft") is not True:
        raise GateError("the release must still be a draft when the asset gate runs")
    if release.get("prerelease") is not False:
        raise GateError(f"refusing to publish a prerelease: prerelease={release.get('prerelease')!r}")
    return release.get("assets") or []


def _require_uploaded_asset(
    assets_by_name: dict[str, dict],
    name: str,
    expected_size: int,
    prefix: str,
    expected_tag: str,
    missing_note: str,
    size_note: str,
) -> None:
    """One draft asset that must exist, be finished, and be the bytes we checked."""
    asset = assets_by_name.get(name)
    if asset is None:
        raise GateError(f"draft release is missing {missing_note}")
    if asset.get("state") != "uploaded":
        raise GateError(f"draft asset {name} state is {asset.get('state')!r}, not 'uploaded'")
    if asset.get("size") != expected_size:
        raise GateError(
            f"draft asset {name} size mismatch: draft={asset.get('size')!r} {size_note}={expected_size}"
        )
    url = asset.get("browser_download_url") or ""
    if url != f"{prefix}{DOWNLOAD_PATH}/{expected_tag}/{name}":
        raise GateError(f"draft asset {name} is served from an unexpected url: {url}")


def command_draft_assets(args: argparse.Namespace) -> None:
    with open(args.manifest, "rb") as handle:
        manifest = json.load(handle)
    if not isinstance(manifest, dict):
        raise GateError(f"{args.manifest}: top level is not an object")
    prefix = _github_prefix(args.repository)

    if args.release_json == "-":
        release = json.load(sys.stdin)
    else:
        with open(args.release_json, "rb") as handle:
            release = json.load(handle)
    assets_by_name: dict[str, dict] = {}
    for asset in _draft_assets(release):
        if not isinstance(asset, dict):
            raise GateError(f"draft asset is not an object: {asset!r}")
        name = asset.get("name")
        if not isinstance(name, str) or not name:
            raise GateError(f"draft asset without a name: {asset!r}")
        if name in assets_by_name:
            raise GateError(f"draft release has two assets named {name}")
        assets_by_name[name] = asset

    expected_tag = f"desktop-v{args.version}"
    if release.get("tag_name") != expected_tag:
        raise GateError(f"draft tag_name {release.get('tag_name')!r} != {expected_tag!r}")
    if args.expected_id and str(release.get("id")) != str(args.expected_id):
        raise GateError(f"draft id {release.get('id')!r} != created release id {args.expected_id!r}")

    staged_dir = os.path.dirname(os.path.abspath(args.manifest))
    rows = _entry_rows(manifest, prefix, args.version)
    required = {args.manifest_name, f"{args.manifest_name}.sig", *args.require_asset}
    for label, entry, filename in rows:
        required.add(filename)
        _require_uploaded_asset(
            assets_by_name,
            filename,
            entry["size_bytes"],
            prefix,
            expected_tag,
            missing_note=f"asset {filename} ({label})",
            size_note="manifest",
        )

    # The manifest, its signature and the bare binary are exactly what the updater
    # and the installers fetch, yet none of them is a package entry: a draft that
    # never received one used to pass the gate and go public broken.
    for name in sorted(required - {row[2] for row in rows}):
        if not SAFE_FILE_NAME.match(name):
            raise GateError(f"required asset name is not a usable file name: {name!r}")
        staged = os.path.join(staged_dir, name)
        if not os.path.isfile(staged):
            raise GateError(f"required asset {name} has no staged file to compare against: {staged}")
        _require_uploaded_asset(
            assets_by_name,
            name,
            os.path.getsize(staged),
            prefix,
            expected_tag,
            missing_note=f"required asset {name}",
            size_note="staged",
        )

    unexpected = sorted(set(assets_by_name) - required)
    if unexpected:
        raise GateError(f"draft release carries unexpected assets: {', '.join(unexpected)}")

    print(f"draft asset gate: {len(assets_by_name)} assets match the verified manifest")


def build_parser(argv: list[str]) -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = parser.add_subparsers(dest="command", required=True)

    payload = sub.add_parser("payload", help="check a staged manifest against the staged files")
    payload.add_argument("--bin-dir", required=True)
    payload.add_argument("--version", required=True)
    payload.add_argument("--repository", required=True)
    payload.add_argument("--manifest", default="adult-hub-update-manifest.json")
    payload.add_argument("--require", action="append", default=[], metavar="PLATFORM/TYPE")
    payload.add_argument("--allow-unlisted", action="append", default=[], metavar="NAME")
    payload.set_defaults(handler=command_payload)

    draft = sub.add_parser("draft-assets", help="check uploaded draft assets against the manifest")
    draft.add_argument("--release-json", default="-")
    draft.add_argument("--manifest", required=True)
    draft.add_argument("--version", required=True)
    draft.add_argument("--repository", required=True)
    draft.add_argument("--manifest-name", default="adult-hub-update-manifest.json")
    draft.add_argument("--expected-id", default="")
    draft.add_argument("--require-asset", action="append", default=[], metavar="NAME")
    draft.set_defaults(handler=command_draft_assets)
    return parser


def main(argv: list[str]) -> int:
    parser = build_parser(argv)
    args = parser.parse_args(argv)
    try:
        args.handler(args)
    except (GateError, OSError, ValueError, json.JSONDecodeError) as exc:
        print(f"::error::release gate refused publication: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
