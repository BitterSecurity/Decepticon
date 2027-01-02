import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { readEnvironment } from "./environment.js";

const source = new URL("../../../../contracts/settings/environment.json", import.meta.url);
const cases: { name: string; input: string; tui: Record<string, string> }[] =
  JSON.parse(readFileSync(source, "utf8"));

afterEach(() => vi.unstubAllEnvs());

it.each(cases)("local settings: $name", ({ input, tui }) => {
  const dir = mkdtempSync(join(tmpdir(), "local-settings-"));
  try {
    const path = join(dir, ".env");
    writeFileSync(path, input, { mode: 0o600 });
    vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", path);
    vi.stubEnv("SETTING_TEST", undefined);
    vi.stubEnv("export SETTING_TEST", undefined);
    const env = readEnvironment();
    // Restrict diagnostics to synthetic keys. The full map includes the host environment.
    const selected = Object.fromEntries(
      ["SETTING_TEST", "export SETTING_TEST"].filter((key) => Object.hasOwn(env, key)).map((key) => [key, env[key]]),
    );
    expect(selected).toEqual(tui);
    vi.stubEnv("SETTING_TEST", "");
    expect(readEnvironment().SETTING_TEST).toBe("");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("uses only process settings after the local file disappears", () => {
  const dir = mkdtempSync(join(tmpdir(), "local-settings-"));
  try {
    const path = join(dir, ".env");
    vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", path);
    vi.stubEnv("SETTING_TEST", undefined);
    writeFileSync(path, "SETTING_TEST=from-file\n", { mode: 0o600 });
    expect(readEnvironment().SETTING_TEST).toBe("from-file");
    rmSync(path);
    expect(readEnvironment().SETTING_TEST).toBeUndefined();
    vi.stubEnv("SETTING_TEST", "from-process");
    expect(readEnvironment().SETTING_TEST).toBe("from-process");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("uses the selected home file until an explicit Compose file is selected", () => {
  const dir = mkdtempSync(join(tmpdir(), "local-settings-"));
  try {
    const home = join(dir, "home");
    mkdirSync(home);
    writeFileSync(join(home, ".env"), "SETTING_TEST=from-home\n", { mode: 0o600 });
    const explicit = join(dir, "selected.env");
    writeFileSync(explicit, "SETTING_TEST=from-selected\n", { mode: 0o600 });
    vi.stubEnv("SETTING_TEST", undefined);
    vi.stubEnv("DECEPTICON_HOME", home);
    vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", undefined);
    expect(readEnvironment().SETTING_TEST).toBe("from-home");

    vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", explicit);
    expect(readEnvironment().SETTING_TEST).toBe("from-selected");
    vi.stubEnv("SETTING_TEST", "");
    expect(readEnvironment().SETTING_TEST).toBe("");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
