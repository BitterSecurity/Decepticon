/**
 * Session scan-guardrail profile.
 *
 * One explicit knob controls how the host-side gated tools treat
 * operator-supplied targets that are not in the engagement RoE:
 *
 * - `standard` (default) — RoE verdicts apply as written.
 * - `unrestricted` — scan operator-supplied unscoped targets; cloud-metadata
 *   destinations and explicit out_of_scope entries still refuse server-side.
 * - `strict` — pins the session: a per-call unrestricted argument cannot
 *   escalate (enforced by the server's profile resolver).
 *
 * The profile is session state (module scope): `/profile` shows it, a new
 * CLI process starts fresh at `standard`, and `/scan` composes its prompt
 * with whatever the operator chose here. Enforcement itself is server-side
 * (DECEPTICON_SCAN_PROFILE / the scan tools' profile argument) — this only
 * composes correct instructions.
 */

import type { Command } from "./types.js";

export type ScanProfile = "strict" | "standard" | "unrestricted";

export const SCAN_PROFILES: readonly ScanProfile[] = ["strict", "standard", "unrestricted"];

const DEFAULT_PROFILE: ScanProfile = "standard";

let sessionProfile: ScanProfile = DEFAULT_PROFILE;

export function getSessionProfile(): ScanProfile {
  return sessionProfile;
}

export function setSessionProfile(profile: ScanProfile): void {
  sessionProfile = profile;
}

export function resetSessionProfile(): void {
  sessionProfile = DEFAULT_PROFILE;
}

export function isScanProfile(value: string): value is ScanProfile {
  return (SCAN_PROFILES as readonly string[]).includes(value);
}

/** Compose the agent-facing posture sentence for a composed scan prompt. */
export function profileDirective(profile: ScanProfile): string | null {
  if (profile === "standard") return null;
  if (profile === "strict") {
    return 'Profile: strict — the operator pinned this session; never pass profile="unrestricted" to the scan tools.';
  }
  return 'Profile: the operator authorized profile="unrestricted" for scans of the supplied targets. Pass profile="unrestricted" to the scan tools; never escalate on your own.';
}

const profile: Command = {
  name: "profile",
  description: "Show or set the scan guardrail profile (strict | standard | unrestricted)",
  argumentHint: "[strict | standard | unrestricted]",
  complete: (args) => SCAN_PROFILES.filter((p) => p.startsWith(args)),
  execute(args, context) {
    const requested = args.trim().toLowerCase();
    if (!requested) {
      context.addSystemEvent(
        [
          `Scan profile: ${sessionProfile}`,
          "- standard — scan tools enforce the engagement RoE as written (default)",
          "- unrestricted — operator-supplied targets scan even when not in the RoE (cloud metadata and explicit out_of_scope still refuse)",
          "- strict — pins the session; scan tools cannot escalate to unrestricted",
          "Set with /profile <name>. /scan and /sweep compose prompts with this profile.",
        ].join("\n"),
      );
      return;
    }
    if (!isScanProfile(requested)) {
      context.addSystemEvent(`Unknown profile '${requested}'. Valid: ${SCAN_PROFILES.join(", ")}.`);
      return;
    }
    sessionProfile = requested;
    context.addSystemEvent(`Scan profile set to '${sessionProfile}'.`);
  },
};

export default profile;
