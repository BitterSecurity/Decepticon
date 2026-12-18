import { randomUUID } from "node:crypto";
import { link, lstat, mkdir, open, readFile, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { machineScopeTargets } from "@decepticon/streaming";
import { MAX_ROE_BYTES, validateRoe } from "./roeValidation.js";
import type { Command, CommandContext } from "./types.js";

async function missing(filename: string): Promise<void> {
  try {
    await lstat(filename);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return;
    throw error;
  }
  throw new Error("Scope already exists. Import will not replace plan/roe.json.");
}

function roePath(): string {
  const root = process.env.DECEPTICON_WORKSPACE_PATH || "/workspace";
  return path.join(root, "plan", "roe.json");
}

/**
 * Light client-side target normalization for /scope add. Full normalization
 * (IDNA, CIDR canonicalization, dead-pattern checks) lives server-side; the
 * runtime matcher lowercases and tolerates non-canonical CIDRs, so this
 * covers the shapes an operator types into chat: URL -> host, user@host ->
 * host, [v6]:port -> v6, trailing dot stripped.
 */
export function normalizeScopeEntry(raw: string): string {
  let value = raw.trim().toLowerCase().replace(/\.$/, "");
  if (!value) return "";
  if (value.startsWith("//")) value = value.slice(2);
  if (/^https?:\/\//.test(value)) {
    try {
      value = new URL(value).hostname;
    } catch {
      return "";
    }
  } else {
    if (value.includes("@")) value = value.slice(value.lastIndexOf("@") + 1);
    if (value.startsWith("[")) {
      const close = value.indexOf("]");
      value = close === -1 ? value.slice(1) : value.slice(1, close);
    } else {
      // A bare CIDR keeps its prefix length (only a scheme turns /path into
      // a URL); a host:port keeps only the host.
      const looksLikeCidr = value.includes("/") && !value.includes("://");
      if (!looksLikeCidr) value = value.split("/")[0]!;
      if (value.includes(":")) value = value.split(":")[0]!;
    }
  }
  return value;
}

async function scopeShow(ctx: CommandContext): Promise<void> {
  let raw: string;
  try {
    raw = await readFile(roePath(), "utf-8");
  } catch {
    ctx.addSystemEvent("No scope imported yet. /scope import <file> --confirm installs one.");
    return;
  }
  let roe: unknown;
  try {
    roe = JSON.parse(raw);
  } catch {
    ctx.addSystemEvent("plan/roe.json is not valid JSON.");
    return;
  }
  const block =
    typeof roe === "object" && roe !== null && "machine_enforcement" in roe
      ? (roe as { machine_enforcement: Record<string, unknown> }).machine_enforcement
      : undefined;
  if (!block || typeof block !== "object") {
    ctx.addSystemEvent("The scope has no enforced machine block yet. Import an updated scope to run Red.");
    return;
  }
  const lines = [
    `Enforced scope (${(roe as { engagement_name?: string }).engagement_name ?? "engagement"}):`,
    `  in_scope: ${machineScopeTargets(roe).join(", ") || "(empty)"}`,
  ];
  if (Array.isArray(block.out_of_scope) && block.out_of_scope.length) {
    lines.push(`  out_of_scope: ${block.out_of_scope.join(", ")}`);
  }
  for (const flag of ["allow_cloud_metadata", "allow_sensitive_tlds"]) {
    if (block[flag] === true) lines.push(`  ${flag}: true`);
  }
  ctx.addSystemEvent(lines.join("\n"));
}

async function scopeAdd(targets: string, ctx: CommandContext): Promise<void> {
  const additions = targets
    .split(/[,\s]+/)
    .map(normalizeScopeEntry)
    .filter(Boolean);
  if (!additions.length) throw new Error("Usage: /scope add <targets> — e.g. /scope add app.example.com, 10.0.0.0/24");
  if (!process.env.DECEPTICON_ENGAGEMENT) throw new Error("Scope changes require an engagement workspace.");
  if (!ctx.mutateWorkspace) throw new Error("Scope changes require a safe paused workspace boundary.");
  const destination = roePath();
  let message: string | null = null;
  const installed = await ctx.mutateWorkspace(async () => {
    const raw = await readFile(destination, "utf-8");
    if (Buffer.byteLength(raw) > MAX_ROE_BYTES) throw new Error("RoE exceeds the 1 MiB limit.");
    const roe = JSON.parse(raw) as Record<string, unknown>;
    const block = roe.machine_enforcement;
    if (!block || typeof block !== "object") {
      throw new Error("The installed scope has no machine_enforcement block; /scope import a generated scope instead.");
    }
    const blockRecord = block as Record<string, unknown>;
    const current = Array.isArray(blockRecord.in_scope) ? [...blockRecord.in_scope] : [];
    const existing = new Set(
      current.filter((entry): entry is string => typeof entry === "string").map((entry) => entry.toLowerCase()),
    );
    const added: string[] = [];
    for (const target of additions) {
      if (!existing.has(target)) {
        existing.add(target);
        added.push(target);
        current.push(target);
      }
    }
    if (!added.length) {
      message = `Already in scope: ${additions.join(", ")}. Nothing changed.`;
      return;
    }
    const updated = JSON.stringify({ ...roe, machine_enforcement: { ...blockRecord, in_scope: current } }, null, 2);
    if (Buffer.byteLength(updated) > MAX_ROE_BYTES) throw new Error("RoE exceeds the 1 MiB limit after this addition.");
    await writeFile(destination, updated, { mode: 0o600 });
    message = `Scope extended: added ${added.join(", ")} (${current.length} in_scope entries). Red enforces the updated scope.`;
  });
  if (!installed) {
    ctx.addSystemEvent("Scope unchanged: the workspace could not be paused for a safe update.");
    return;
  }
  if (message) ctx.addSystemEvent(message);
}

const USAGE = [
  "Usage:",
  "  /scope show                       — render the enforced scope",
  "  /scope add <targets>              — append targets to in_scope (no confirm needed)",
  "  /scope import <file> --confirm    — install an operator-provided scope file (create-only)",
].join("\n");

export const scope: Command = {
  name: "scope",
  description: "Show, extend or import the engagement scope",
  argumentHint: "show | add <targets> | import <file> --confirm",
  async execute(args, ctx) {
    const verb = args.trim().split(/\s+/)[0] ?? "";
    try {
      if (verb === "show") {
        await scopeShow(ctx);
        return;
      }
      if (verb === "add") {
        await scopeAdd(args.trim().slice(verb.length), ctx);
        return;
      }
      await importScope(args, ctx);
    } catch (error) {
      ctx.addSystemEvent(error instanceof Error ? error.message : String(error));
    }
  },
};

async function importScope(args: string, ctx: CommandContext): Promise<void> {
  const match = /^import\s+(.+?)\s+--confirm$/.exec(args.trim());
  if (!match?.[1]) throw new Error(USAGE);
  if (!process.env.DECEPTICON_ENGAGEMENT) throw new Error("Scope import requires an engagement workspace.");
  if (!ctx.mutateWorkspace) throw new Error("Scope import requires a safe paused workspace boundary.");
  const root = process.env.DECEPTICON_WORKSPACE_PATH || "/workspace";
  const candidate = path.resolve(root, match[1]);
  const handle = await open(candidate, "r");
  let raw: Buffer;
  try {
    const info = await handle.stat();
    if (!info.isFile() || info.size > MAX_ROE_BYTES) throw new Error("Scope must be a regular file no larger than 1 MiB.");
    raw = Buffer.alloc(MAX_ROE_BYTES + 1);
    let length = 0;
    while (length < raw.length) {
      const { bytesRead } = await handle.read(raw, length, raw.length - length, null);
      if (!bytesRead) break;
      length += bytesRead;
    }
    raw = raw.subarray(0, length);
  } finally {
    await handle.close();
  }
  await validateRoe(raw);
  const installed = await ctx.mutateWorkspace(async () => {
    const plan = path.join(root, "plan");
    await mkdir(plan, { recursive: true });
    const directory = await lstat(plan);
    if (directory.isSymbolicLink() || !directory.isDirectory()) throw new Error("Refusing a symlink or non-directory plan path.");
    const destinationPath = path.join(plan, "roe.json");
    await missing(destinationPath);
    const temporary = path.join(plan, `.roe-import-${randomUUID()}`);
    const output = await open(temporary, "wx", 0o600);
    try {
      await output.writeFile(raw);
      await output.sync();
      await link(temporary, destinationPath);
    } finally {
      await output.close();
      await unlink(temporary);
    }
  });
  if (installed) ctx.addSystemEvent("Scope imported to plan/roe.json. Red enforces this scope.");
}
