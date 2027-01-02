import { machineScopeTargets } from "@decepticon/streaming";
import { randomUUID } from "node:crypto";
import { link, lstat, mkdir, open, unlink } from "node:fs/promises";
import path from "node:path";
import { publishTrustedRoe, setTrustedHostOwner } from "../utils/trustedState.js";
import { MAX_ROE_BYTES, validateRoe } from "./roeValidation.js";
import type { Command } from "./types.js";

// OpenShell lets a wildcard rule reach a private address only through
// allowed_ips, and prefers that rule over an approved IP range (#2457).
export const WILDCARD_NOTICE = "Wildcards cover public addresses only. Internal hosts they match will look as if they do not exist, even if their IP range is in scope. List internal hosts by exact name.";

async function missing(filename: string): Promise<void> {
  try {
    await lstat(filename);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return;
    throw error;
  }
  throw new Error("Scope already exists. Import will not replace plan/roe.json.");
}

export const scope: Command = {
  name: "scope",
  description: "Import an operator-provided engagement scope (create-only)",
  argumentHint: "import <file> --confirm",
  async execute(args, ctx) {
    try {
      const match = /^import\s+(.+?)\s+--confirm$/.exec(args.trim());
      if (!match?.[1]) throw new Error("Usage: /scope import <file> --confirm");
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
        await setTrustedHostOwner(plan);
        const destination = path.join(plan, "roe.json");
        await missing(destination);
        const temporary = path.join(plan, `.roe-import-${randomUUID()}`);
        const output = await open(temporary, "wx", 0o600);
        try {
          await output.writeFile(raw);
          await output.sync();
          // Trusted authority is published first. A read-only or unavailable
          // trusted mount cannot strand an untrusted workspace-only scope.
          await publishTrustedRoe(root, raw);
          await link(temporary, destination);
          await setTrustedHostOwner(destination);
        } finally {
          await output.close();
          await unlink(temporary);
        }
      });
      if (!installed) return;
      ctx.addSystemEvent("Scope imported to plan/roe.json. Red enforces this scope.");
      const targets = machineScopeTargets(JSON.parse(raw.toString("utf8")));
      if (targets.some((target) => target.includes("*"))) ctx.addSystemEvent(WILDCARD_NOTICE);
    } catch (error) {
      ctx.addSystemEvent(error instanceof Error ? error.message : String(error));
    }
  },
};
