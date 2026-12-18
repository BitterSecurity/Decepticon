/**
 * /scan and /sweep — compose a scan instruction for the agent.
 *
 * Thin prompt composers, not new agent plumbing: the agent already has the
 * direct scan surface (scan_targets / mass_scan, RoE-gated host egress with
 * scan profiles), so a command only has to hand it the operator's targets
 * and posture in an unambiguous form. The session profile (/profile) rides
 * along; /sweep means "expand and sweep" (mass_scan semantics) with an
 * explicit expansion cap.
 */

import { getSessionProfile, profileDirective, type ScanProfile } from "./profile.js";
import type { Command, CommandContext } from "./types.js";

const USAGE = [
  "Usage: /scan <targets> [--ports <spec>] [--profile <standard|strict|unrestricted>]",
  "       /sweep <targets> [--ports <spec>] [--max-hosts <n>] [--profile <...>]",
  "Targets: hosts, URLs, CIDRs, ip-ip ranges or @file — comma separated.",
].join("\n");

interface ParsedArgs {
  readonly targets: string[];
  readonly ports?: string;
  readonly profile?: ScanProfile;
  readonly maxHosts?: number;
  readonly error?: string;
}

export function parseScanArgs(args: string): ParsedArgs {
  const tokens = args.trim().split(/\s+/).filter(Boolean);
  const targets: string[] = [];
  let ports: string | undefined;
  let profile: ScanProfile | undefined;
  let maxHosts: number | undefined;

  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i]!;
    switch (token) {
      case "--ports":
        ports = tokens[++i];
        if (!ports) return { targets: [], error: "--ports needs a value, e.g. --ports 80,443 or --ports 1-1024" };
        break;
      case "--profile": {
        const value = tokens[++i]?.toLowerCase();
        if (value !== "standard" && value !== "strict" && value !== "unrestricted") {
          return { targets: [], error: "--profile needs standard, strict or unrestricted" };
        }
        profile = value;
        break;
      }
      case "--max-hosts": {
        const value = Number(tokens[++i]);
        if (!Number.isInteger(value) || value <= 0) return { targets: [], error: "--max-hosts needs a positive number" };
        maxHosts = value;
        break;
      }
      default:
        if (token.startsWith("--")) return { targets: [], error: `unknown flag '${token}'` };
        targets.push(token);
    }
  }
  if (targets.length === 0) return { targets: [], error: "no targets given" };
  return { targets, ports, profile, maxHosts };
}

export function composeScanPrompt(
  targets: readonly string[],
  options: { ports?: string; profile?: ScanProfile; mass: boolean; maxHosts?: number },
): string {
  const profile = options.profile ?? getSessionProfile();
  const lines = [
    `Scan these targets and report the results: ${targets.join(", ")}`,
    "- Use the scan tools (scan_targets / mass_scan), not bash.",
  ];
  if (options.ports) lines.push(`- Ports: scan exactly this port spec: '${options.ports}'.`);
  if (options.mass) {
    const cap = options.maxHosts ? `max_hosts=${options.maxHosts}` : "the default max_hosts=256";
    lines.push(`- Sweep: expand the targets (CIDRs, ranges, lists) and use mass_scan with ${cap}.`);
  }
  if (options.maxHosts && !options.mass) lines.push(`- Expansion cap: max_hosts=${options.maxHosts}.`);
  const directive = profileDirective(profile);
  if (directive) lines.push(`- ${directive}`);
  lines.push(
    "- Refused hosts: report the RoE reason code as tested coverage; do not retry them with bash.",
    "- Save raw results under recon/ in the engagement workspace and summarize open services by host.",
  );
  return lines.join("\n");
}

function runScan(args: string, context: CommandContext, mass: boolean): void {
  if (!process.env.DECEPTICON_ENGAGEMENT) {
    context.addSystemEvent("Scans run inside an engagement. Start or select an engagement first.");
    return;
  }
  const parsed = parseScanArgs(args);
  if (parsed.error) {
    context.addSystemEvent(parsed.error);
    return;
  }
  if (!parsed.targets.length) {
    context.addSystemEvent(USAGE);
    return;
  }
  const profile = parsed.profile ?? getSessionProfile();
  const banner = mass ? "Sweep queued" : "Scan queued";
  context.addSystemEvent(
    `${banner}: ${parsed.targets.join(", ")} · profile: ${profile}${parsed.ports ? ` · ports: ${parsed.ports}` : ""}`,
  );
  context.submit(
    composeScanPrompt(parsed.targets, {
      ports: parsed.ports,
      profile,
      mass,
      maxHosts: parsed.maxHosts,
    }),
  );
}

export const scan: Command = {
  name: "scan",
  description: "Scan targets with the agent's scan tools (RoE-gated)",
  argumentHint: "<targets> [--ports <spec>] [--profile <p>]",
  execute(args, context) {
    runScan(args, context, false);
  },
};

export const sweep: Command = {
  name: "sweep",
  aliases: ["masscan"],
  description: "Mass-scan a CIDR, range or target list (bounded expansion)",
  argumentHint: "<cidr-or-list> [--ports <spec>] [--max-hosts <n>]",
  execute(args, context) {
    runScan(args, context, true);
  },
};
