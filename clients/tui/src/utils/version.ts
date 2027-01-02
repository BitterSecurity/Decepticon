import { readFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

function launcherVersion(value: string | undefined): string | undefined {
  const version = value?.trim()
    .replace(/^v/, "")
    .replace(/^(\d+\.\d+\.\d+)\.dev0$/, "$1-dev");
  return version && !["0.0.0", "dev", "latest"].includes(version) ? version : undefined;
}

function checkoutVersion(packageDir: string): string | undefined {
  // Only consult the repo in the source layout. A standalone package may
  // have an unrelated VERSION file somewhere above its installation.
  const clients = dirname(packageDir);
  if (basename(packageDir) !== "tui" || basename(clients) !== "clients") return undefined;
  try {
    const base = readFileSync(join(dirname(clients), "VERSION"), "utf8").trim();
    if (/^\d+\.\d+\.\d+$/.test(base)) return base + "-dev";
  } catch {
    // Standalone packages need not include the repository metadata.
  }
  return undefined;
}

function localVersion(): string {
  // Both src/utils and dist/utils are two levels below package.json.
  const dir = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
  const checkout = checkoutVersion(dir);
  if (checkout) return checkout;
  try {
    const pkg = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
    const version = pkg?.version;
    if (typeof version === "string" && version.trim() && version !== "0.0.0") return version;
  } catch {
    // No trustworthy numeric version is available.
  }
  return "dev";
}

export const CLI_VERSION = launcherVersion(process.env.DECEPTICON_VERSION) ?? localVersion();
