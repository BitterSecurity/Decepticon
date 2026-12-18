# Local finding evidence contract

`decepticon.tools.reporting.evidence_contract` validates references in local
finding/report documents. It accepts the existing `evidence_pointer` format and
optional structured metadata adapted from the SaaS finding document model.

Run against a local engagement workspace on Linux/WSL:

```sh
DECEPTICON_SKIP_BOOT=1 python -m decepticon.tools.reporting.evidence_contract \
  --root ~/.decepticon/workspace/example findings/FIND-001.md
```

The command prints JSON containing `valid`, `references`, and `errors`. Exit 0
means the contract passes; exit 1 means it fails. Library callers can use
`validate_finding_document(root: Path, document: str)` or
`validate_evidence_metadata(root: Path, metadata: object)`.

## Authored metadata

```yaml
---
id: FIND-001
evidence_pointer: findings/evidence/FIND-001-response.txt
evidence_manifest:
  - path: findings/evidence/FIND-001-response.txt
    label: Response log
    role: observation
    supports: The service returned HTTP 403
attack_steps:
  - label: Observe response
    status: observed
    evidence_refs:
      - findings/evidence/FIND-001-response.txt
---
```

The manifest is optional. Each reference supplies `path`, `label`, `role`, and
nullable `supports`; missing label/role default to the filename/`artifact`.
Legacy pointers and step references are deduplicated by path, preserving manifest
metadata. Duplicate manifest paths are errors. Legacy text steps remain accepted.
Structured steps accept `observed` or `untested` status. These are caller-authored
descriptions, never independent validation of an observation.

## Filesystem contract

Documents must be Markdown under `findings/` or `report/`. References must be
inside `findings/evidence/`, `recon/evidence/`, `exploit/evidence/`, or the existing
OSS `evidence/` tree (including terminal recordings). No extension allowlist is
imposed on evidence; the validator does not execute, render, or read its content.

Paths are canonical relative POSIX paths. Absolute paths, empty/`.`/`..`
segments, backslashes, whitespace, URL encoding, fragments, query strings,
control characters and colon are rejected. Paths are never decoded or normalized
into acceptable input. The caller-selected root is resolved once per open;
symlinks in every component beneath that root, including links within the
workspace, are rejected using directory-relative `O_NOFOLLOW` opens. Evidence
must be an accessible regular file. Missing files, directories, sockets and
FIFOs fail validation. Descriptor traversal protects against symlink replacement
during open. The implementation targets Linux/WSL, where these OS flags exist.

A finding document is limited to 1 MiB; manifests to 100 entries; structured
steps to 30; references per step to 100; metadata text to 2000 characters; paths
to 1024 characters. Oversized or malformed values produce errors. YAML uses a
safe loader and rejects duplicate/non-string mapping keys. Markdown without
frontmatter remains readable and returns no declared references.

## Interpretation and limits

`valid` means declared references were well formed and accessible when checked.
It does not prove the finding, verify a claim in `supports`, or establish artifact
integrity. Callers must inspect `errors`; returned references can include
unavailable files when `valid` is false. Files may change after validation;
consumers must perform their own safe open when later reading evidence. The
validator does not scan Markdown links, infer ownership from filenames, inspect
SARIF/KG documents, discover an entire directory tree, or promote findings.
This is an opt-in public reporting contract; agent execution and existing report
exporters are not wired to it. Future Blue Cell/report consumers can reuse the
structured references without treating authored metadata as trusted telemetry.

## Share a reviewed evidence pack

The local pack utility is separate from the engagement exporter and the
evidence-reference validator. Stop all writers to the workspace before
reviewing or exporting. `--workspace-stopped` records your acknowledgement;
the utility cannot determine whether other processes are running. Use Python
3.13+ on Linux/WSL and physical paths (no symlink components).

Review only the workspace-relative files you intend to share:

```sh
python3 scripts/evidence_pack.py review ~/.decepticon/workspace/example \
  findings/FIND-001.md findings/evidence/FIND-001-sanitized.txt \
  --workspace-stopped
```

Review lists each selected filename, its byte count and SHA-256, the total
count and size, and a `sha256` for the exact proposed ZIP. It writes no pack
and does not print artifact contents. Inspect the selected names and contents
locally for credentials, personal data, internal identifiers and customer
material. Nothing is scanned or automatically redacted. To redact, prepare
a separate sanitized copy and explicitly select it instead of the original.
Confirm that the sanitized report itself does not disclose sensitive filenames
or references.

Only explicit regular files under `findings/`, `report/`, `evidence/`,
`recon/evidence/` or `exploit/evidence/` can be selected. The utility does not
walk directories or follow pointers, links, or other document contents. For
portable archive names, selections use ASCII letters, digits, `_`, `-`, `.`
and `/`; hidden names, trailing dots, Windows device names and case collisions
are rejected. Symlinks, hard-linked files and special files are refused. A pack
can contain at most 256 selected files and 512 MiB of artifact data.

If the selection is safe to share, pass the digest from the completed review:

```sh
python3 scripts/evidence_pack.py export ~/.decepticon/workspace/example ./share.zip \
  findings/FIND-001.md findings/evidence/FIND-001-sanitized.txt \
  --workspace-stopped --accept-sha256 "$REVIEWED_SHA256"
```

Export aborts if any of the proposed ZIP bytes differ from the reviewed
digest. It never writes into the workspace. Use a trusted existing destination
directory outside the workspace, on a filesystem that supports hard links and
Unix permissions. The ZIP is owner-only and never overwrites an existing
destination. It is not encrypted. A forced stop can leave an owner-only
`.evidence-pack-*.tmp` file in the destination directory; remove it when the
export is no longer running.

The ZIP contains an offline `INDEX.md`, a `SHA256SUMS` manifest covering the
index and each selected artifact, and the original selected bytes under
`artifacts/`. Verify it locally before sharing or inspecting its contents:

```sh
python3 scripts/evidence_pack.py verify ./share.zip --expect-sha256 "$REVIEWED_SHA256"
```

Verification does not extract files, render content, or fetch URLs. Without
`--expect-sha256`, it checks internal integrity only: someone can replace a
pack with a different internally consistent one. To check it against what was
reviewed, obtain the reviewed ZIP digest from the sender through a trusted
channel. Even a verified pack contains untrusted data; do not open artifacts as
active content.

### View one artifact offline

Generate a private HTML preview from an existing pack:

```sh
python3 scripts/evidence_pack.py view ./share.zip ./preview.html findings/FIND-001.md \
  --expect-sha256 "$REVIEWED_SHA256"
```

The viewer verifies the pack before producing a page with its index and one
explicitly selected UTF-8 text artifact, up to 64 KiB. It does not render the
artifact as markup, start a server, or load remote resources. The owner-only
output is a new copy of the selected content: inspect it locally and share it
only if you intend to share those bytes.

### Pin a pack to a reviewed revision

After reviewing the finding revision and pack, pass both reviewed SHA-256
digests to `scripts/evidence_review.py create PACK REVISION RECEIPT
--expect-pack-sha256 HASH --expect-revision-sha256 HASH`. The receipt stores
digests, not paths or contents. Keep it somewhere trusted; it is not signed.
`status RECEIPT PACK REVISION` verifies the pack and distinguishes an unchanged
revision from changed or missing content. A changed revision requires a new
review before reusing the old pack.

A capture outside the reviewed pack may be registered at creation with
`--disposable-capture FILE --expires YYYY-MM-DD`. Use
`preview-expiry RECEIPT PACK CAPTURE --as-of YYYY-MM-DD` to see whether that
exact capture is eligible for cleanup. The preview never removes anything or
expires the reviewed pack.
