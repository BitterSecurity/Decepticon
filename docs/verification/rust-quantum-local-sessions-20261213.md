# Rust Quantum local session metadata verification

Task branch: `feat/quantum-local-sessions`. The task worktree was created from
fetched `origin/main` `b76905a7b7354edd855f0cbcbd277e386234c1d8`, then
integrated the read-only CLI PR #1331 while it was open. After #1331 merged,
only this task's commit was rebased onto merged `main` `d7ea8e81`.

## What the test exercises

The integration test builds the actual `quantum-agent-api` 0.0.1 router with
its in-memory record store and the Decepticon operator router. It creates two
owned threads, one foreign engagement thread and one foreign workspace thread
through HTTP, then launches the compiled `quantum_local`
process against the listener, requests successive one-record pages, touches
the older thread so update order differs from creation order, checks
the two owned UUIDs and output projection, then confirms the complete thread
search response is unchanged. This exercises the API's real search implementation
without a model request or Postgres container. Unit tests separately serve
malformed foreign, legacy, unsupported assistant and overfull pages through a loopback listener to
confirm the CLI rejects them even if a server violates its filter.

## Local checks

- Before the explicit workspace-binding correction, `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --bin quantum_local --test quantum_local_cli` exited 0 after 40.01 seconds of compilation. Six binary unit and three spawned-process integration tests passed; zero failed. The real API test observed the updated older thread first, an empty third page, no private title or workspace in output, and unchanged server thread records after the CLI searches.
- Before that correction, `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --bin quantum_local --test quantum_local_cli -- -D warnings` exited 0 after 38.07 seconds of checking, with no diagnostics.
- Host C: free space first fell to 5,127,933,952 bytes, below the shared 5 GiB floor of 5,368,709,120 bytes; WSL `/` had 825,803,427,840 bytes free. Cargo did not start for the final correction at that point. After C: recovered to 6,959,370,240 bytes free, `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --bin quantum_local --test quantum_local_cli` ran against source commit `6ee83a6a` and exited 0: six binary unit tests and three spawned-process integration tests passed, zero failed. The matching focused Clippy command with `-D warnings` exited 0. `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check` also exited 0. C: free space after Clippy was 6,953,046,016 bytes. The recovery's cause was not attributed to this task.

An independent reviewer inspected the source against merged base `d7ea8e81`. The static contract review and no-comments pass found zero issues. After C: recovered, the reviewer ran the same focused test command on commit `0c98847c`; all nine tests passed. The reviewer also ran the compiled CLI's help command and checked that a public DNS endpoint exits 2 before any request. The independent verdict is PASS+NOTES. The reviewer did not rerun Clippy; the author run above passed on the same Rust source.

## Limits

An in-memory API route is not an installed Decepticon graph server. No real
model dispatch, Postgres persistence, service process ownership, workspace
authorization, transcript recovery or Manul desktop flow is measured in this
unit. The search uses a read-only POST route; the CLI does not add an execution
grant. The caller-supplied engagement filter and returned metadata are not
authorization evidence.
