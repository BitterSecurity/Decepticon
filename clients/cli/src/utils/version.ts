/**
 * CLI version — read from package.json at runtime.
 *
 * We use runtime fs.readFileSync (not JSON import) because the CLI's
 * tsconfig rootDir is src/ and package.json lives outside src/.
 */

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

function readVersion(): string {
  // Prefer the injected release tag (set by the launcher from ~/.decepticon/.version)
  // so the status bar reflects the actual running deployment version, not the
  // npm package version baked into the Docker image.
  const envVersion = process.env.DECEPTICON_VERSION?.trim()
    .replace(/^v/, "")
    .replace(/^(\d+\.\d+\.\d+)\.dev0$/, "$1-dev");
  if (envVersion && !["0.0.0", "dev", "latest"].includes(envVersion)) return envVersion;

  try {
    const __filename = fileURLToPath(import.meta.url);
    const __dirname = dirname(__filename);
    // version.ts → src/utils/version.ts → ../../package.json
    const pkgPath = join(__dirname, "..", "..", "package.json");
    const pkg = JSON.parse(readFileSync(pkgPath, "utf8")) as { version?: string };
    return pkg.version && pkg.version !== "0.0.0" ? pkg.version : "2.2.2-dev";
  } catch {
    return "2.2.2-dev";
  }
}

export const CLI_VERSION = readVersion();
