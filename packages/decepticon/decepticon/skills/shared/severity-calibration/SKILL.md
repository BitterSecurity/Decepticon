---
name: severity-calibration
description: Choose honest CVSS metrics and decide what deserves high or critical severity. Load before you rate a finding.
metadata:
  subdomain: analyst
  when_to_use: "severity, cvss, rate finding, high critical, severity_rationale, overrated, downgrade, calibration"
  upstream_ref: "Adapted from usestrix/strix strix/skills/analysis/severity_calibration.md (Apache-2.0)"
---

# Severity Calibration

CVSS turns metrics into a number. This skill is about choosing the metrics
honestly. Rate after you have shown reachability and argued the other side with
the `counterevidence` skill. Severity is a conclusion, not a starting position.

Before you rate anything high or critical, ask whether a serious audit or bounty
team would accept that rating. If the answer is "only with a chain of
assumptions", rate the weakness you proved, not the worst case you can imagine.

## Anchors

**Critical** — decisive control or mass data access by a realistic attacker:
- Unauthenticated remote code execution, or code execution by any user on an
  internet-facing surface.
- Full authentication bypass, or authentication that is trivial to forge.
- Mass extraction of other users' or tenants' sensitive data.
- Compromise of signing keys or credentials with broad infrastructure access.

**High**
- Code execution that needs a common, non-privileged role.
- Privilege escalation across a real trust boundary.
- Object-level authorization failure that exposes sensitive data at scale.
- SQL injection that reaches real data.
- SSRF that demonstrably reaches internal services or credentials.

**Medium**
- Stored XSS in a limited context, or reflected XSS that needs interaction.
- CSRF on a meaningful state change.
- Authorization gaps on lower-value objects.
- A high-impact issue limited by a constraint that you confirmed.

**Low or informational**
- Missing headers, cookie flags and verbose errors.
- Self-XSS, and open redirect with no token leakage.
- Rate-limit or enumeration issues with no demonstrated impact.

## Often overrated

These need unusual, demonstrated circumstances to exceed medium:
- Clickjacking on non-sensitive actions, and TLS or header findings.
- Memory-safety issues with no reachable attacker input.
- Anything that already requires administrator, shell or physical access.
- Session weaknesses that need a stolen cookie or an intercepted link, unless
  the same finding shows how to obtain it.
- "Could matter if chained with" steps that you have not proved.

## Downgrade, do not delete

A privileged role, internal-only reach or a narrow precondition lowers severity
and belongs in `severity_rationale`. It is not a reason to drop the finding.

Missing evidence about exposure lowers your confidence, not the severity. "I
could not confirm that this is internet-facing" does not mean "this is internal".

## Checklist for high and critical

If any of these is false, drop a level:

- [ ] The attack path is realistic, in scope and free of unproven steps.
- [ ] An attacker can obtain the starting position, and `PR` and `AC` say so.
- [ ] The impact was demonstrated. `C:H` or `I:H` means broad read or write, not
      one record.
- [ ] No constraint you found limits exploitation in a way you left out.
- [ ] Reachability rests on evidence, not on an assumption about deployment.

Compute the score with `cvss_score`, and store the vector and version with it.
If the computed severity disagrees with these anchors, check `PR`, `AC` and the
impact metrics first. Correct the metric that is wrong. Do not override the
result. Explain any remaining difference in `severity_rationale`.
