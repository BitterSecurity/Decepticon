"""Create local evidence receipts, check revisions, and preview disposable expiry.

Receipts contain hashes, counts and an optional expiry date, not source paths or
file contents. They are not signatures; retain them in a trusted location.
No command deletes or modifies evidence or captures.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import secrets
import struct
import sys
import zipfile
from pathlib import Path

import evidence_pack as pack

_MAX_RECEIPT = 4096


def _hash_file(base: int, path: Path) -> str:
    with pack._regular_file(base, "/".join(path.parts[1:])) as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def _read_receipt(base: int, path: Path) -> dict:
    with pack._regular_file(base, "/".join(path.parts[1:])) as file:
        data = file.read(_MAX_RECEIPT + 1)
    if len(data) > _MAX_RECEIPT:
        raise pack.PackError("receipt is too large")

    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise pack.PackError("duplicate receipt field")
            result[key] = value
        return result

    receipt = json.loads(data, object_pairs_hook=unique)
    if not isinstance(receipt, dict) or set(receipt) not in (
        {"version", "pack_sha256", "revision_sha256", "artifact_count"},
        {"version", "pack_sha256", "revision_sha256", "artifact_count", "disposable"},
    ):
        raise pack.PackError("invalid receipt fields")
    if (
        type(receipt["version"]) is not int
        or receipt["version"] != 1
        or type(receipt["artifact_count"]) is not int
        or not 1 <= receipt["artifact_count"] <= pack._MAX_FILES
        or any(
            not isinstance(receipt[key], str) or not pack._SHA256.fullmatch(receipt[key])
            for key in ("pack_sha256", "revision_sha256")
        )
    ):
        raise pack.PackError("invalid receipt values")
    if "disposable" in receipt:
        disposable = receipt["disposable"]
        if (
            not isinstance(disposable, dict)
            or set(disposable) != {"sha256", "expires"}
            or not isinstance(disposable["sha256"], str)
            or not pack._SHA256.fullmatch(disposable["sha256"])
            or not isinstance(disposable["expires"], str)
        ):
            raise pack.PackError("invalid disposable reference")
        _date(disposable["expires"])
    return receipt


def _date(value: str) -> dt.date:
    try:
        result = dt.date.fromisoformat(value)
    except ValueError as error:
        raise pack.PackError("date must be YYYY-MM-DD") from error
    if result.isoformat() != value:
        raise pack.PackError("date must be YYYY-MM-DD")
    return result


def _publish(base: int, destination: Path, receipt: dict) -> None:
    data = (json.dumps(receipt, sort_keys=True, separators=(",", ":")) + "\n").encode()
    with pack._directory(base, destination.parts[1:-1]) as parent:
        name = f".evidence-receipt-{secrets.token_hex(16)}.tmp"
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with pack._open_fd(name, flags, parent=parent) as fd:
            try:
                with os.fdopen(fd, "wb", closefd=False) as file:
                    file.write(data)
                    file.flush()
                    os.fsync(fd)
                os.link(
                    name,
                    destination.name,
                    src_dir_fd=parent,
                    dst_dir_fd=parent,
                    follow_symlinks=False,
                )
            finally:
                os.unlink(name, dir_fd=parent)
        os.fsync(parent)


def _checked_pack(base: int, path: Path, receipt: dict):
    digest, artifacts = pack._verify(base, path, receipt["pack_sha256"])
    if len(artifacts) != receipt["artifact_count"]:
        raise pack.PackError("receipt artifact count does not match pack")
    return digest, artifacts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    create = commands.add_parser(
        "create", help="pin an explicitly reviewed revision to a verified pack"
    )
    create.add_argument("pack")
    create.add_argument("revision", help="explicitly selected finding or report file")
    create.add_argument("receipt", help="new receipt path; never overwritten")
    create.add_argument("--expect-pack-sha256", type=pack._digest_arg, required=True)
    create.add_argument("--expect-revision-sha256", type=pack._digest_arg, required=True)
    create.add_argument("--disposable-capture", help="explicitly classify this file as disposable")
    create.add_argument("--expires", help="disposable capture expiry date (YYYY-MM-DD)")
    status = commands.add_parser("status", help="verify the pack and compare a selected revision")
    status.add_argument("receipt")
    status.add_argument("pack")
    status.add_argument("revision")
    preview = commands.add_parser(
        "preview-expiry", help="read-only eligibility preview; never deletes"
    )
    preview.add_argument("receipt")
    preview.add_argument("pack")
    preview.add_argument("capture", help="explicit capture file to compare")
    preview.add_argument("--as-of", required=True, help="comparison date (YYYY-MM-DD)")
    args = parser.parse_args()
    try:
        with pack._open_fd("/", pack._DIR_FLAGS) as base:
            if args.action == "create":
                if (args.disposable_capture is None) != (args.expires is None):
                    raise pack.PackError("--disposable-capture and --expires must be used together")
                digest, artifacts = pack._verify(
                    base, pack._absolute(args.pack), args.expect_pack_sha256
                )
                revision = _hash_file(base, pack._absolute(args.revision))
                if revision != args.expect_revision_sha256:
                    raise pack.PackError("revision does not match expected SHA-256")
                receipt = {
                    "version": 1,
                    "pack_sha256": digest,
                    "revision_sha256": revision,
                    "artifact_count": len(artifacts),
                }
                if args.disposable_capture is not None:
                    capture = _hash_file(base, pack._absolute(args.disposable_capture))
                    if capture in {digest, revision, *(item.sha256 for item in artifacts)}:
                        raise pack.PackError("disposable capture matches reviewed evidence")
                    receipt["disposable"] = {
                        "sha256": capture,
                        "expires": _date(args.expires).isoformat(),
                    }
                _publish(base, pack._absolute(args.receipt), receipt)
                result = {
                    "created": True,
                    "pack_sha256": digest,
                    "revision_sha256": revision,
                    "artifact_count": len(artifacts),
                }
            else:
                receipt = _read_receipt(base, pack._absolute(args.receipt))
                digest, artifacts = _checked_pack(base, pack._absolute(args.pack), receipt)
                if args.action == "status":
                    try:
                        revision = _hash_file(base, pack._absolute(args.revision))
                    except FileNotFoundError:
                        revision = None
                    result = {
                        "status": "missing"
                        if revision is None
                        else "same"
                        if revision == receipt["revision_sha256"]
                        else "different",
                        "pack_sha256": digest,
                        "artifact_count": len(artifacts),
                    }
                else:
                    as_of = _date(args.as_of)
                    capture = _hash_file(base, pack._absolute(args.capture))
                    disposable = receipt.get("disposable")
                    protected = {
                        digest,
                        receipt["revision_sha256"],
                        *(item.sha256 for item in artifacts),
                    }
                    eligible = (
                        disposable is not None
                        and capture == disposable["sha256"]
                        and capture not in protected
                        and as_of >= _date(disposable["expires"])
                    )
                    result = {"eligible": eligible, "deleted": False}
        print(json.dumps(result, sort_keys=True))
        return 0
    except (
        pack.PackError,
        OSError,
        ValueError,
        zipfile.BadZipFile,
        NotImplementedError,
        struct.error,
    ) as error:
        print(f"Evidence review refused: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
