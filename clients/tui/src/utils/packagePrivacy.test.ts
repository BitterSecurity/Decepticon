import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

it.each(["tui", "shared/streaming"])("keeps local work out of the %s tarball", (name) => {
  const source = fileURLToPath(new URL(`../../../${name}/`, import.meta.url));
  const root = mkdtempSync(join(tmpdir(), "client-package-"));
  try {
    for (const file of ["package.json", ".npmignore", ".gitignore"]) {
      if (existsSync(join(source, file))) copyFileSync(join(source, file), join(root, file));
    }
    for (const parent of [root, join(root, "src"), join(root, "dist")]) {
      for (const dir of [".agents", ".audit", ".codex", ".claude", ".decepticon", ".dogfood", ".entire", ".worktrees"]) {
        const local = join(parent, dir, "nested");
        mkdirSync(local, { recursive: true });
        writeFileSync(join(local, "local.txt"), "synthetic");
      }
      for (const file of [".env", ".env.local", "private.pem", "private.key", "CLAUDE.md"]) {
        writeFileSync(join(parent, file), "synthetic");
      }
    }
    writeFileSync(join(root, "src/index.ts"), "");
    writeFileSync(join(root, "dist/index.js"), "");
    const args = ["pack", "--dry-run", "--json", "--ignore-scripts", "--offline"];
    const cli = process.env.npm_execpath;
    const output = execFileSync(cli ? process.execPath : "npm", cli ? [cli, ...args] : args, {
      cwd: root,
      encoding: "utf8",
    });
    const paths = JSON.parse(output)[0].files.map((file: { path: string }) => file.path);
    expect(paths.sort()).toEqual(["dist/index.js", "package.json", "src/index.ts"]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 20_000);
