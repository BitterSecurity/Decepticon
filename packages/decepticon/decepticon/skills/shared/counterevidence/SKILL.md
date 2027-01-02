---
name: counterevidence
description: Decide when a security candidate is confirmed, ruled out or still open, and argue against a finding before recording it. Load before you close or file a candidate.
metadata:
  subdomain: analyst
  when_to_use: "close candidate, rule out, false positive, negative result, counterevidence, proof gap, unverified, before filing finding"
  upstream_ref: "Adapted from usestrix/strix strix/skills/analysis/counterevidence.md (Apache-2.0)"
---

# Counterevidence and Closure

Proving a bug is half the job. The other half is proving that a candidate is
not a bug. This applies to every candidate, whether it came from a scanner, a
code read, a crawl or a hunch.

## Three ways a candidate ends

| State | What you must have | How it is recorded |
|---|---|---|
| Confirmed | A working PoC with a negative control, or a complete source → control → sink → impact trace plus evidence that the path is reachable | A finding. Without an independent reproduction it stays `verification_status: unverified` |
| Ruled out | The specific control that makes it safe, where it is, and a check that it runs on the attacker's path | `verification_status: false_positive`, or a negative result |
| Open proof gap | A plausible candidate you could neither confirm nor rule out | `unverified`, or an informational entry, naming the missing proof |

"I moved on" is not a state. To rule something out, complete this sentence:

> This is safe because `<control>` at `<file:line or observed behavior>` `<does
> what>` before `<sink>`, on every path an attacker can reach.

If you cannot, it is an open proof gap. Say so. Closing an uncertain candidate
as ruled out is how real vulnerabilities are missed.

## What does not rule a candidate out

- **Trust in a library.** "The ORM handles it" is not evidence. Check that
  call, with those arguments, in that context. An HTML escaper does nothing in
  a script context, and a path joiner is not a containment check.
- **A control on another path.** A guard on the common route does not protect a
  sibling route, an internal caller, a batch job or an admin alias.
- **A control at the wrong time.** Validation before a redirect, containment
  after extraction, or an ownership check after the object was returned.
- **A control that fails open.** A hardening flag set inside a swallowed
  exception, an overridable parser option, an allowlist that is empty by default.
- **A safe sibling.** One guarded call site says nothing about the others.
- **Missing information.** "I found no caller" or "I could not start the
  service" is an open proof gap, not proof of safety.
- **Difficulty.** A failed build or missing credentials is a blocker to record.
- **Configurability.** "An operator could add a filter" describes a deployment
  that may not exist. Judge what ships and what is reachable.
- **Being internal or authenticated.** That lowers severity. It does not make
  the behavior safe.

## What does rule a candidate out

- You ran the attack, it failed, and you know why. A 403 alone is not a reason.
- You can point at the control and show that it runs on every reachable path,
  before the effect, with no fail-open branch.
- The sink is inert in this context, and you can say what makes it inert.
- The input is not attacker-controlled, and you traced it to a trusted origin.

Send the payload that should work if the bug were real together with a benign
variant. Blocked payload plus working variant shows that the control works.
Both failing shows only that the endpoint is broken or unreachable.

## Before you record a finding

1. **Argue the other side.** Look for the guard you missed, the deployment that
   constrains it, and the precondition you assumed.
2. **Write down what you found** in `## Controls and Limitations`. Name a real
   constraint and why it does not neutralize the finding. If there is none, say
   what you checked. "None" is not an answer.
3. **Be honest in `verification_rationale`.** A static trace that you could not
   execute is not a reproduction. Name the missing runtime proof.
4. **Say what would change the severity** in `severity_rationale`: the one fact
   that would raise or lower it.

A scanner hit with no trace, or a pattern that is "usually dangerous", is not an
open proof gap. Name the input, the path, the missing control and the effect. If
any of these is a guess, keep working or record it as a hypothesis.

Closure can be reopened. If you have the credentials, service or path that an
earlier attempt lacked, return the new evidence so the existing record is
updated instead of creating a second one.
