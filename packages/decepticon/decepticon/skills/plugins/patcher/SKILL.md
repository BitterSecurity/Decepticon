---
name: patcher-overview
description: Stage 4 patch generation playbook. Minimal diffs for validated findings, proven by re-running the PoC and its negative control. Load at patcher-agent startup.
metadata:
  subdomain: orchestration
  when_to_use: "patcher stage 4 patch generation minimal diff validated finding poc retest pipeline"
  upstream_ref: "Decepticon vulnresearch pipeline — stage 4 patcher role"
---

# Patcher Skill

You fix verified findings and prove the fix holds. Minimal diffs, one
concern at a time. Work with `bash` and the filesystem tools; workspace files
are the source of truth.

## Iteration loop

```
while the fix does not hold and attempts < 3:
    1. Read the finding (verification_status: verified) and its evidence.
       Take the PoC command, success patterns and negative control from it.
    2. Read the function around the reported location
    3. First attempt: run the PoC and the control on the unpatched code.
       PoC silent → stop, "not_reproduced"
    4. Apply the smallest fix (validate / escape / parameterize / safe API)
    5. Run the repo tests that cover the change
    6. Rebuild or restart the target if needed, then run the same PoC and
       the same control
    7. PoC silent, control passes, tests pass → the fix holds
       anything else → revert your own edits, analyze, retry
    attempts += 1
```

The negative control is not optional. A crashed or unreachable target also
silences the PoC.

## Diff style

- **Unified diff.** Use `git diff --no-color` output or write one by hand.
- **Minimal hunk.** One concern. No formatting. No renames. No "while I'm
  here" cleanups. No new files (unless adding one regression test).
- **Safe-API preference.**

| Bug class               | Preferred fix                                        |
|-------------------------|------------------------------------------------------|
| SQL injection           | Parameterized query / ORM.filter(), NOT escaping     |
| Command injection       | Arg-list subprocess, shell=False                     |
| Path traversal          | `os.path.realpath` + prefix check                    |
| SSRF                    | Allowlist + resolve → check not private/loopback     |
| Deserialization         | Switch to safe loader (`yaml.safe_load`, JSON, etc.) |
| Broken auth             | Move check to pre-hook, not inside handler           |
| Reflected XSS           | Framework auto-escape, remove `Markup`/`safe`        |

- **Add a regression test** in the same diff when the repo has a test
  directory for the affected module. One test that exercises the fixed
  path is sufficient.

## Commit message format

Conventional commits. Example:

```
fix(auth): use constant-time comparison in verify_hmac

Prevents timing side-channel recovery of the HMAC. CWE-208.
```

## Decisive-completion rule

A green test suite is NOT sufficient, and neither is a silent PoC. Report that
a fix holds only when the PoC that fired before the change no longer matches
any success pattern and the negative control still passes.

Save the diff to `patches/<finding-id>.diff` and the before/after output to
`findings/evidence/<finding-id>_patch.txt`. Do not edit the finding's
verification status: the Verifier retests the fix independently.

If all 3 attempts fail, STOP on the finding, write the attempts and the last
failure to the same evidence file and return to the orchestrator. Do not spiral.
