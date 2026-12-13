# Rust workspace verifier: local evidence

The #1263 focused Rust test run used `cargo +1.100 test --locked --lib verification::tests` from `runtime/quantum-agent` on 2026-12-07. It completed 11 tests successfully; the live OpenShell test was ignored as designed. `cargo +1.100 fmt --all -- --check` and `git diff --check` passed. This is compile and unit evidence, not a live sandbox result.

After merging `main` at `a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`, the server check passed. Harness 0.0.2 renamed the test helper to `create_quantum_agent`; the first library test compilation exposed the old name, which was corrected. The rerun passed 11 focused tests with the live test ignored; the full library run passed 300 tests with 2 ignored. Library Clippy with `-D warnings`, format, and diff checks passed. An isolated OpenShell gateway returned a healthy HTTP 200 response with version 0.1.11 on its local health endpoint. No sandbox has been admitted in this run yet.

To run the opt-in test against a local gateway, build the sandbox image from
the current source and make it available to that gateway. The published
`:latest` image is missing the managed daemon path described below.

```sh
docker build -f containers/sandbox.Dockerfile -t decepticon-sandbox:current-source .
cd runtime/quantum-agent
DECEPTICON_OPENSHELL_ENDPOINT=http://127.0.0.1:8080 \
DECEPTICON_OPENSHELL_IMAGE=decepticon-sandbox:current-source \
cargo +1.100 test --locked --lib live_openshell_workspace_verifier -- --ignored
```

The test creates a unique temporary host workspace with `192.0.2.1/32` as its approved RoE scope and no OSINT hosts. It makes no target network probe. It uses a real `LocalBindingResolver` admission, runs `printf EXPLOITED` and the mandatory `printf DENIED` control in the managed sandbox, checks complete CVSS and distinct signals, and requires the verifier's `/kill_session` cleanup to succeed. It then deletes only the fixture's derived sandbox name through the OpenShell SDK and waits for deletion, including when provisioning or verification fails.

The temporary host workspace cannot be `/workspace` on this WSL host. This test therefore calls the private verifier with its admitted daemon binding; it does not exercise the full `admitted_tool` host `/workspace` path mapping. That path still needs a container run with a mounted `/workspace` fixture before #1263 is considered end-to-end verified.

The exact #1263 release API image built locally as
`sha256:41c2fe894609ad9f36d3e0602626b22e2738884d33af30512763e5d9b7bc4182`
from revision `fd21d39e`; it runs as a non-root user and returned HTTP 200
from `/ok`. Its assistant list registered `finding_verifier` once. The API
container used a local OpenShell 0.1.11 gateway and a synthetic TEST-NET RoE.

The published sandbox image at digest
`sha256:1a0413a7f741b3e476a22dbfa82145b6ea604cb793028432cf6e94f81a255bff`
failed live admission because its OCI `/workspace` is root-owned mode `0755`.
The current source Dockerfile sets mode `1777`. A local copy with only that
mode corrected passed admission, but the managed daemon command failed: the
published image does not contain
`/usr/local/lib/decepticon-sandbox/decepticon_sandbox/server/managed_start.py`.
The current source tree and Dockerfile do contain and copy that script. The
test deleted each failed sandbox and waited for deletion. The obsolete test
images were removed after diagnosis. A fresh image built from the current
sandbox Dockerfile and a passing live verifier run are still required; the
published image is not evidence of #1263 end-to-end parity.

After merging `main` at `3022d2c2dfad7deade7fd0ce8f24fb1974d7a92b`,
Rust format and `git diff --check` passed. This source-only check does not
replace the earlier focused/full library results or the missing current-source
OpenShell sandbox run. No current-source sandbox image was built in that pass.

The branch now stacks on draft PR #1286 (which stacks on #1285). The merged
server selects the workspace verification tool before the admitted Bash and
browser groups for `finding_verifier` and the optional `verifier` role.
At combined code head `3be8ddd9`, 11 focused verifier tests passed and one
live OpenShell test was ignored. Locked `cargo +1.100 test --all-targets
--quiet -- --test-threads=1` passed 382 library tests with eight ignored,
plus two server, four time-window and one operator API tests. All-targets
Clippy with `-D warnings`, Rustfmt and diff check passed. The shared build
policy admitted these checks with 9.86 GiB free on C:; the final source image
and a live verifier run remain unmeasured. The combined test covers the #1285
and #1286 source in this stack, but does not verify their separate PR heads.

## Updated stacked-base source check (2026-12-08)

Merged updated #1286 head `3809916d`, including #1285 and main
`75e3f1ddf7b928fa3d05ddd511999d7600badfc8`, without force push.
The merge completed without conflicts. On combined code head `7908932c`,
Rustfmt, locked Cargo metadata without dependency builds, and
`git diff --check` passed. The 378-library-test and Clippy result recorded
for #1286 does not include this branch's finding verifier, so it cannot
verify the new combined head.

Windows C: free space was 5,357,617,152 bytes after these source checks,
below the user-set 5 GiB build admission. Current-source Cargo, final
sandbox image, and a live admitted `/workspace` finding-verifier flow
remain unmeasured. This PR remains a draft.

## Current stacked base integration (2026-12-13)

Merged updated #1286 head `03c5dad221668c58340f34a8b555578f7e4bd357`
into the clean #1263 task branch without rewriting history. The Rust server
keeps the verifier tool, admitted browser tools, separate public-web tools,
and the newer budget middleware. The unique #1263 changelog entry and both
README explanations were retained. Rustfmt and diff checks passed. Prior
focused, serial all-targets and Clippy results predate this merge. A current
sandbox image, live admitted `/workspace` verifier result, and current-source
API/CLI flow remain required before review readiness.

## Latest-main integration and live result (2026-12-13)

After browser PR #1286 squash-merged into `main` at `f2937aeb`, this branch
merged that exact main without rewriting history. The PR diff is confined to
the verifier tool, its role wiring, tests, documentation and changelog. The
server retains both the new verifier and the already merged browser and KG
tool sets. Rustfmt and `git diff --check` passed. The current-source focused
verifier suite passed 11/11 with its opt-in live case ignored; the locked
serial all-targets Rust suite passed (436 library cases, including ignored
environment-gated tests, plus its binary and integration tests). All-targets
Clippy with `-D warnings` passed.

The opt-in test then passed **1/1 in 13.38 seconds** against the local
OpenShell v0.1.12 gateway and sandbox image
`sha256:ec32ad47c514125408ce79089ea6ba1e6580da6ec7614b80ac2ac4d5196eb8de`.
That image contains the current Python sandbox source and Obscura from the
verified #1300 base; this PR changes no sandbox source or Dockerfile. The
test created a temporary approved `192.0.2.1/32` TEST-NET workspace, obtained
an admitted `LocalBindingResolver` session, ran `printf EXPLOITED` and the
mandatory `printf DENIED` control through the managed daemon, checked the
distinct signals, output hashes, CVSS 3.1 score, and session cleanup, then
deleted and waited for its own sandbox. `docker ps` showed only the preexisting
gateway and Neo4j containers afterward.

This live run calls the verifier with an admitted daemon binding from a host
temporary path. The full `admitted_tool` state-to-host `/workspace` mapping
inside a current Rust API container, a model-driven verifier tool call, and
CLI/TUI parity remain unmeasured. They are separate v3 release gates. This
PR does not register the six optional plugin graphs or switch the default
Python service.
