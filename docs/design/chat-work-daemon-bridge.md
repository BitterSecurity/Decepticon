# Work-owned daemon and transport bridge

## Goal

The native work host can construct one session daemon transport for a claimed engagement without accepting a caller-supplied workspace path or deriving a second sandbox name from RoE hashes. Every sandbox command, including daemon startup, checks the current run claim, approved scope, time window and live OpenShell identity.

## Existing boundaries

`WorkSandboxResolver::ensure_approved` creates or reuses the stable per-work sandbox. `WorkAdmissionSource` binds a claimed run to its exact live runtime and supplies current/renew readers. `OpenShellTransport` invokes its reader before every daemon request and never retries an ambiguous mutating exec. The retained Python daemon starter currently computes a legacy sandbox name from the policy hash and runs raw commands before `LocalAdmissionSource` attaches. The work path cannot call that starter unchanged. A claimed run has no per-run failure transition yet.

## Shapes considered

1. Call `start_managed_daemon` with a synthetic legacy workspace and let it select a sandbox. This violates the one-sandbox-per-work identity and could start a new sandbox after an RoE change.
2. Duplicate the entire Python daemon startup in `work.rs`. This gives the work flow independent guards but forks security and readiness logic that later Rust porting must reconcile.
3. Refactor the starter's command core to accept an explicit verified sandbox name and a required pre-command admission guard. Keep a legacy wrapper that derives its old name and checks its policy, and add a work wrapper whose guard comes from `WorkAdmissionSource`. Then construct `OpenShellTransport` only after matching daemon readiness and another current proof.

Choose shape 3. Naming and authorization stay with their owners. The low-level daemon code handles only one command/readiness protocol. The guard is required by its type, so the work path cannot accidentally use an unguarded overload.

## Data and sequence

`WorkBinding { source: Arc<WorkAdmissionSource>, transport: Arc<OpenShellTransport>, daemon: Arc<SandboxDaemonClient>, sandbox_name }` is process-local. It is built only from `ClaimedWorkRun`, the protected `WorkStore` and a configured `WorkSandboxResolver`. The resolver validates its pinned image and work-owned identity; no native request carries a sandbox name. The binding is not serialized into graph state.

1. Re-read the claimed run at a fresh clock, call `ensure_approved`, then re-read the claim. An uncertain sandbox create outcome stops setup.
2. Attach `WorkAdmissionSource`, comparing the original protected run and live sandbox proof.
3. Start the retained daemon in the source's exact work-owned sandbox name. Before each raw authenticated exec, its guard repeats the source's current/renew proof and checks receipt expiry. After each exec, it checks again. Readiness must report the same daemon PID and start identity. A timeout or broken stream has unknown outcome and is not replayed automatically.
4. Repeat the protected/live proof after readiness. Construct `OpenShellTransport` with the source's current and renew readers; constructor verification must succeed. Wrap it in `SandboxDaemonClient` and `SandboxBackend` for later Quantum graph use.
5. Any failure after a claim is recorded with a generation-scoped `Claimed → NeedsAttention` transition. It blocks a second start until explicit operator recovery. A failed source check closes the transport. Dropping a binding does not mark the run ended or automatically rerun a command.

The daemon is still the current Python code inside a pinned sandbox image. Replace it with Rust as a separate parity-tested step without changing this work/run authorization contract.

## Verification gate

Check the legacy wrapper's unchanged sandbox name and startup payload. Test the explicit-name starter with a fake command executor and guard, including guard refusal before the first command, refusal between startup and health, changed PID/start identity, timeout with unknown outcome and no retry. Test WorkBinding setup with a fake gateway for claimed run drift, duplicate/foreign sandbox, window expiry during async checks, and startup failure marking `NeedsAttention`. Then run affected Rust tests via the shared build slot and one native Windows work against a real OpenShell gateway. No UI Start or target-facing graph tool is enabled until that gate passes.

## Accepted deviations

None. Record reviewed deviations here.
