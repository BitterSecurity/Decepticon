---
name: fix-verification
description: Prove that a code fix closes the whole vulnerability without breaking legitimate callers, and know when to withhold it. Load before writing, reviewing or retesting a patch.
metadata:
  subdomain: analyst
  when_to_use: "fix, patch, remediation, retest, verify fix, regression, incomplete fix, bypass, breaking change"
  upstream_ref: "Adapted from usestrix/strix strix/skills/analysis/fix_verification.md (Apache-2.0)"
---

# Fix Verification

Someone may merge your patch without repeating your analysis. An unverified fix
turns your uncertainty into their commit.

## Judge in this order

1. The current state is classified correctly: vulnerable, safe or unproven.
2. The fix closes the broken security boundary completely.
3. Legitimate behavior still works.
4. The repository's own checks pass.
5. The change follows the repository's conventions.
6. The patch contains only what 1–5 require.

Never trade an earlier item for a later one. A small, tidy patch that leaves the
boundary open is a failure.

## Before you edit

- State the security invariant in one sentence: "Only the owning tenant may read
  this record." If you cannot state it, you cannot tell whether a patch enforces it.
- Find the narrowest place where it can be enforced.
- Look for the codebase's own validator or helper before writing one.
- Pick a legitimate workflow and note its expected result. It must still pass
  afterwards, including the final state and not only the status code.

## List every path first

List each route, handler, job and sink that the finding names, plus every sibling
with the same shape: same resource, same helper, same mount. After the patch,
quote the `file:line` that enforces the invariant for each one.

These are not enforcing lines:
- A guard that only authenticates. It says who may call, not whose record they
  may touch.
- A shared helper you did not open. Quote the line that compares the caller with
  the resource.
- A control behind a feature flag, a report-only mode or an optional setting.

Apply the same search to other shapes:
- **Leaked secret:** every other place that logs, returns, caches or exports it.
- **Race or replay:** every other writer of the same state. The check and the
  write must be atomic.
- **Missing limit:** every other route that verifies the same secret or code.

Fix each open path, or state plainly that it stays open and why.

## Who uses this code today

Find the legitimate callers: clients, scripts, schedules, webhooks, support
tools, tests and links that were already sent. Released apps and devices in the
field are callers even when their code is not in the repository. Then classify
the change:

| Class | Meaning | What to do |
|---|---|---|
| Refuses only the attacker | Every legitimate request behaves as it does today | Deliver the patch |
| Needs an operator step | One configuration value, migration or rotation, and legitimate requests keep working meanwhile | Deliver it, with the step stated first |
| A caller must change | Some caller must send something new, or loses access | Withhold that part and describe the rollout |

If you cannot tell, treat it as the last class. A claim about a device, partner
or proxy that you cannot source is a question for the owner, not a fact.

## Gates

Run these in order. A failure means revise or withhold.

1. **Applies.** The diff contains nothing unrelated, and the narrowest syntax or
   type check passes.
2. **Closes.** The original PoC fired before the change and no longer fires. The
   negative control still passes, so the target is not simply down.
3. **Covers.** The invariant holds on every path in your list. Vary the encoding,
   the case, the entry point and the values just outside an allowlist.
4. **Preserves.** The legitimate workflow still works. Every symbol you removed
   or renamed has no remaining user.
5. **Checks.** The repository's own formatter, linter, type checker and nearest
   tests pass. A test that asserted the vulnerable behavior changes with the fix.

Record the commands and their results. Mark anything that you did not execute as
`not run`, with the reason. Never describe it as passing.

## What disqualifies a fix

- It blocks your payload but not the class of input.
- It acts at the wrong layer, after the value was used or where callers bypass it.
- It fails open when the new check errors.
- It depends on each caller passing the right flag.
- It weakens authentication, isolation, validation or logging elsewhere.

## When to withhold

Withhold when the fix depends on a product decision, when a legitimate caller
would have to change, or when you could not establish that the path is real. Do
not patch a nearby weakness instead. Say what you would change, why you did not,
and what the owner must decide.

For a secret found in source, the first step is always to rotate it. Deleting it
from the newest commit does not revoke it.
