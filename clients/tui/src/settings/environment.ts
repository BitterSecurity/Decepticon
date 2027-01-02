/** Read local settings without importing any command or model catalog. */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { parseEnv } from "node:util";

export type Environment = Readonly<Record<string, string | undefined>>;

// The TUI can read the local Compose file even when its environment is not
// inherited. Keep the merged values private and out of diagnostics.
export function readEnvironment(): Environment {
  const path = process.env.DECEPTICON_COMPOSE_ENV_FILE
    ?? join(process.env.DECEPTICON_HOME ?? "/decepticon-home", ".env");
  let configured: Record<string, string | undefined> = {};
  try { configured = parseEnv(readFileSync(path, "utf8")); }
  catch { /* Standalone CLI: fall back to its process environment. */ }
  return { ...configured, ...process.env };
}
