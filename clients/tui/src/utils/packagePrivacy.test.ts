import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

const fixture = new URL("../../../../contracts/privacy/package-files.json", import.meta.url);
const cases: { directories: string[]; files: string[] } = JSON.parse(readFileSync(fixture, "utf8"));

it.each(["tui", "shared/streaming"])("keeps local work out of the %s tarball", (name) => {
  const source = fileURLToPath(new URL(`../../../${name}/`, import.meta.url));
  const root = mkdtempSync(join(tmpdir(), "client-package-"));
  try {
    for (const file of ["package.json", ".npmignore", ".gitignore"]) {
      if (existsSync(join(source, file))) copyFileSync(join(source, file), join(root, file));
    }
    expect(cases.files).toContain("CLAUDE.md");
    expect(cases.directories).toContain(".audit");
    expect(cases.directories.length).toBeGreaterThanOrEqual(8);
    expect(cases.files.length).toBeGreaterThanOrEqual(5);
    const entries = [...cases.directories, ...cases.files];
    expect(new Set(entries).size).toBe(entries.length);
    for (const entry of entries) {
      expect(entry).toMatch(/^\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*$/);
    }
    for (const parent of [root, join(root, "src"), join(root, "dist")]) {
      for (const dir of cases.directories) {
        const local = join(parent, dir);
        mkdirSync(join(local, "nested"), { recursive: true });
        writeFileSync(join(local, "local.txt"), "synthetic");
        writeFileSync(join(local, "nested/local.txt"), "synthetic");
      }
      for (const file of cases.files) writeFileSync(join(parent, file), "synthetic");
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
