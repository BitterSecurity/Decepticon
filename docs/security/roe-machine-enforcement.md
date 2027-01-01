# RoE machine enforcement

The operator/client owns reviewed `plan/roe.json`. Soundwave can prepare a
separate candidate; it cannot rewrite that protected scope. See
[provisioning](../roe-provisioning.md) and the
[extension contract](../design/extension-contract.md).

The `machine_enforcement` block is enforced by OpenShell for sandboxed
execution, plus time-window middleware. On the Python package path, research
tools that open connections from the agent host process (`ai_surface`,
`tech_detection`, `subdomain_takeover`) evaluate every target and every
redirect hop against the same block through a shared fail-closed gate. A
missing, malformed, blockless, or empty-`in_scope` RoE refuses their egress
with `ROE_CONFIG_MISSING`. Absent state is never read as configured state
(`MachineEnforcement()` is unconfigured by construction). Source Quantum does
not register those Python research tools.

| Control | Enforced by |
| --- | --- |
| Network scope (`in_scope`, `out_of_scope`, `forbidden_destinations`, `allow_cloud_metadata`, `allow_sensitive_tlds`) | The engagement sandbox's OpenShell policy, compiled by [`policy_compiler`](../../packages/decepticon/decepticon/middleware/policy_compiler.py) |
| Execution time (`authorized_windows`, `blackout_windows`) | Source Quantum [`time_window.rs`](../../runtime/quantum-agent/src/time_window.rs). Python package path [`TimeWindowMiddleware`](../../packages/decepticon/decepticon/middleware/time_window.py) |

There is no application-layer target or command check for sandboxed tools. The former RoE guardrail
middleware (target extraction, `forbidden_command_patterns`, request pacing,
concurrency limits, the `.abort` marker and the `audit/roe-decisions.jsonl`
decision ledger) was removed; `decepticon.middleware.roe` remains importable for
one release as an inert, deprecated shim.

## Supported fields

| Field | Default | Runtime use |
| --- | --- | --- |
| `in_scope` | empty list | Compiled into allowed OpenShell endpoints; an empty list is a compile error |
| `out_of_scope` | empty list | Must not intersect `in_scope` (compile error) |
| `forbidden_destinations` | empty list | Must not be covered by `in_scope` (compile error) |
| `allow_cloud_metadata` | false | Controls the built-in IMDS denials checked at compile time |
| `allow_sensitive_tlds` | false | Controls the `.gov`, `.mil`, `.edu`, `.int` compile-time check |
| `authorized_windows` | empty list | When nonempty, runs execute only inside a listed interval |
| `blackout_windows` | empty list | Runs never execute inside a listed interval |
| `forbidden_command_patterns`, `max_concurrent_connections`, `min_inter_request_delay_ms` | unset | **Not enforced.** Compiling an RoE that sets them logs a warning and returns it in `CompiledRoePolicy.warnings`; remove them |

`MachineEnforcement` has no `mode` field; a legacy `mode` key is ignored.

Permission flags must be JSON booleans (`true` or `false`). Strings, numbers,
nulls, arrays and objects are rejected, not coerced into authorization.
Operator validation refuses such a document before provisioning; an existing
invalid document loads as unconfigured and cannot admit a sandbox.

Scope lists accept strings or `{ "target": "...", "type": "..." }` objects. `*`
matches one DNS label, not the apex or deeper descendants. Endpoint ports are
pinned by `DECEPTICON_OPENSHELL_ROE_PORTS`; binaries by
`DECEPTICON_OPENSHELL_ROE_BINARIES` (default: any binary).

Window entries accept `{ "start": "<ISO datetime>", "end": "<ISO datetime>" }`
or a two-element pair. Both endpoints require an explicit UTC offset (`Z` or
a numeric offset) and are normalized to UTC; intervals include the start and
exclude the end. Blackout windows take precedence over authorized windows.
Malformed fields, missing or timezone-naive endpoints, and nonpositive
intervals invalidate the whole machine block rather than being discarded.
Operator validation refuses the document; loading an existing invalid document
returns unconfigured rules, so admission and time-window middleware refuse it.
Omitted window fields and empty lists impose no time restriction on an
otherwise configured RoE. A timezone-naive evaluation clock is refused, not
interpreted in the host's local timezone.

## Trusted authorization state

``plan/roe.json`` and ``approvals/`` live in the engagement workspace that a
shared-workspace sandbox can write. The launcher and Compose configure a
host-only trusted state root (``DECEPTICON_TRUSTED_STATE_ROOT``, mounted at
``/run/decepticon/trusted`` in runtime services and never into the sandbox).
The Python package path reads the approved RoE bytes from that trusted copy
and requires the agent-writable workspace copy to match byte-for-byte; a
missing or changed copy is ``ROE_CONFIG_MISSING`` (fail-closed).
The runtime mounts the trusted root read-only and mounts only the bound
engagement's ``approvals/`` directory read-write. The ``unbound`` mount used
when Compose starts without an engagement does not grant approval access:
the runtime rejects an unbound ``/workspace`` authorization lookup.
The launcher creates the approvals bind source as the host user before Compose
starts. On Linux, launcher-managed Compose runs the agent as that same
non-root UID:GID so it can read the private trusted RoE and write approvals.
The root-running TUI uses that UID:GID when it publishes a new scope into
the host bind, including both the workspace copy and trusted copy.
On Linux, start the launcher as a regular host user with a non-root primary
group. A root launcher without an explicit runtime owner is rejected before
Compose starts, since its private RoE would otherwise be unreadable by the
non-root agent. An explicit ``DECEPTICON_RUNTIME_USER`` under a root launcher
is for a pre-provisioned scope whose trusted and workspace files already have
matching runtime ownership. A newly generated root-owned private scope is not
readable by that non-root runtime.
Direct Compose operators must create the bind source and set
``DECEPTICON_RUNTIME_USER`` to the owner UID:GID of the trusted files; Compose
refuses to create a missing bind source as root. Direct Compose also requires a
reviewed trusted ``roe.json`` that matches the workspace copy for a scoped
engagement. An unbound direct Compose start must create
``${DECEPTICON_HOME}/trusted/unbound/approvals`` before ``docker compose up``;
no authorization is granted by that empty directory.
Operator provisioning paths (launcher scope creation/draft edit, ``/scope import``,
``decepticon provision-roe``, and engagement materialization) write the trusted
copy. New TUI and Python materialization writes publish trusted bytes before
exclusively creating the workspace copy; launcher direct creation and draft
edits also publish trusted bytes first. A rejected trusted write leaves no
new workspace-only scope, and an interrupted workspace write can retry. An existing
workspace-only scope is never silently promoted on upgrade:
``decepticon start`` requires the operator to review its file and confirm its
SHA-256 before creating the trusted copy. A noninteractive start refuses that
one-time transition; the operator must run an interactive start first.
Host-only library deployments outside Compose must configure
``DECEPTICON_TRUSTED_STATE_ROOT`` (or the per-engagement
``DECEPTICON_TRUSTED_STATE_DIR``) to enable the same binding.
An explicitly empty or relative trusted-state path is rejected. A launcher-bound
process requires host-owned state and rejects a conflicting workspace label.
Only unbound processes with both location settings absent retain legacy
workspace-only reads. RoE reads require a
regular file and reject symlinks and FIFOs before reading. The launcher,
Python trusted-state reader, and TUI limit RoE input to 1 MiB;
oversized files are refused rather than loaded into memory.

## Network scope

OpenShell is the only network-boundary authority. The trusted admission
resolver compiles the machine block into an OpenShell `SandboxPolicy` and
attaches it at sandbox creation, so the sandbox is born confined. The policy
applies to every connection any process in the sandbox opens, including
redirects, subresources and traffic started by tools the agent runs. Admission
verifies that the effective policy matches the compiled RoE and is rechecked
before every execution; a changed RoE revokes the binding.

When `DECEPTICON_TRUSTED_STATE_ROOT` or `DECEPTICON_TRUSTED_STATE_DIR` is set,
the Rust runtime reads a host-owned `roe.json` and requires the workspace's
`plan/roe.json` to contain identical bytes. OpenShell admission repeats that
comparison on every admitted operation, including after the first binding.
Configured trusted paths must be absolute; a present but empty path is refused
instead of falling back to workspace authorization files.
The trusted root must be mounted only into the runtime,
never into an agent-writable sandbox. The default Compose stack mounts this
root read-only and mounts only the selected approvals directory read-write
([#2200](https://github.com/BitterSecurity/Decepticon/pull/2200)). For a runtime
mounted at `/workspace`, the launcher sets `DECEPTICON_RUNTIME_ENGAGEMENT` to
select the engagement under that root; an unbound `/workspace` is refused.
The Rust time-window middleware still reads workspace RoE; changing that
WorkV1 graph source requires the paused-checkpoint compatibility proof in
[#2044](https://github.com/BitterSecurity/Decepticon/issues/2044).

## Execution time windows

Time-window middleware runs right after the engagement context in the
orchestrator and every target-acting specialist (the `time-window` slot). It
checks the current time at the very start of a run and before every model call.
Source Quantum implements that slot in `runtime/quantum-agent/src/time_window.rs`.
The Python package path uses `TimeWindowMiddleware`.
For an admitted WorkV1 graph, source Quantum fails the run
with `ROE_CONFIG_MISSING` before a model call if the approved RoE file or its
time-window block is missing, unreadable or malformed. The normal Compose
`langgraph` service mounts the approved workspace at `/workspace`; this refusal
covers broken or absent policy access.

Outside the window the run **pauses** with an interrupt whose payload
is `{"kind": "decepticon.time_window", "phase", "code", "detail", "resume_at"}`.
`resume_at` is the next instant the window allows work: the start of the next
authorized window or the end of the current blackout. A tool call that is
already executing finishes first, and no model call happens while paused.

`decepticon-cli time-window-resume` resumes paused threads once `resume_at` has
passed (`--watch` keeps it running; `--list` shows paused runs). Compose runs it
as the `time-window-resumer` service. A resumed run re-enters the same hook: if
the window is open it continues exactly where it stopped, otherwise it pauses
again. Without a checkpointer, or when no future window exists, the run ends
instead and its final `AIMessage` carries `decepticon_time_window_stop`. Codes
are `OUTSIDE_TESTING_WINDOW` and `BLACKOUT_WINDOW`.

Planning, reporting and source-analysis roles (soundwave, finding_reporter,
detector, vulnresearch, blue_cell) do not carry the slot, so an engagement can
be planned and reported outside its testing window.

## Scheduled engagements

`decepticon-cli schedule` starts engagement runs on the agent server cron.
Source Compose serves that API from `decepticon-quantum-server`. Published
`v2.2.2` still uses the Python LangGraph server. Two modes:

- `--mode reassess` (default): each tick starts a fresh thread — periodic
  re-assessment / continuous monitoring. Pair it with a baseline diff
  downstream to report only what changed.
- `--mode campaign`: each tick continues one thread — a long engagement that
  progresses across scheduled slots. With `TimeWindowMiddleware` and
  `time-window-resume`, the campaign only works inside its RoE time window and
  resumes across pauses.

```sh
decepticon-cli schedule create --assistant recon --schedule "0 2 * * 1" \
  --engagement acme --workspace /workspace/acme --prompt "weekly external recon"
decepticon-cli schedule list
decepticon-cli schedule delete <cron_id>
```

`--multitask reject` (default) skips a tick while the previous run is still
active. Align the cron expression with the RoE `authorized_windows` so a run
does not start only to pause immediately. Scheduling and triggers never widen
scope: a scheduled run is still bound to the engagement's RoE and OpenShell
policy.

## Example machine block

```json
{
  "machine_enforcement": {
    "in_scope": ["*.example.test", "192.0.2.0/24"],
    "out_of_scope": ["billing.example.test"],
    "authorized_windows": [
      {"start": "2026-11-12T00:00:00Z", "end": "2026-11-12T09:00:00Z"}
    ]
  }
}
```

The real target authorization comes from the operator, not these example values.
