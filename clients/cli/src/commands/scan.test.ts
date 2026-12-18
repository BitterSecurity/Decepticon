import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { composeScanPrompt, parseScanArgs, scan, sweep } from "./scan.js";
import { resetSessionProfile, setSessionProfile } from "./profile.js";
import type { CommandContext } from "./types.js";

function ctxWith(messages: string[], submitted: string[] = []): CommandContext {
  return {
    addSystemEvent: (message) => { messages.push(message); },
    clearEvents: () => {},
    submit: (input) => { submitted.push(input); },
    resume: () => {},
    exit: () => {},
  };
}

describe("scan argument parsing", () => {
  it("parses targets and flags", () => {
    const parsed = parseScanArgs("10.0.0.0/24, app.example.com --ports 1-1024 --profile unrestricted --max-hosts 512");
    expect(parsed.targets).toEqual(["10.0.0.0/24,", "app.example.com"]);
    expect(parsed.ports).toBe("1-1024");
    expect(parsed.profile).toBe("unrestricted");
    expect(parsed.maxHosts).toBe(512);
  });

  it("rejects unknown flags and missing values", () => {
    expect(parseScanArgs("host --wat")?.error).toMatch(/unknown flag/);
    expect(parseScanArgs("host --ports")?.error).toMatch(/--ports needs/);
    expect(parseScanArgs("host --profile speed")?.error).toMatch(/--profile needs/);
    expect(parseScanArgs("host --max-hosts zero")?.error).toMatch(/--max-hosts needs/);
    expect(parseScanArgs("")?.error).toMatch(/no targets/);
  });
});

describe("scan prompt composition", () => {
  afterEach(() => resetSessionProfile());

  it("composes a standard-profile scan prompt without escalation", () => {
    const prompt = composeScanPrompt(["app.example.com"], { mass: false });
    expect(prompt).toContain("app.example.com");
    expect(prompt).toContain("scan tools");
    expect(prompt).not.toContain('profile="unrestricted"');
    expect(prompt).toContain("reason code");
  });

  it("rides the session profile when no explicit profile is given", () => {
    setSessionProfile("unrestricted");
    const prompt = composeScanPrompt(["10.0.0.5"], { mass: false });
    expect(prompt).toContain('profile="unrestricted"');
  });

  it("adds sweep and cap wording for mass scans", () => {
    const prompt = composeScanPrompt(["10.0.0.0/24"], { mass: true, maxHosts: 512, ports: "80,443" });
    expect(prompt).toContain("mass_scan");
    expect(prompt).toContain("max_hosts=512");
    expect(prompt).toContain("'80,443'");
  });
});

describe("/scan and /sweep commands", () => {
  beforeEach(() => {
    vi.stubEnv("DECEPTICON_ENGAGEMENT", "test-engagement");
    resetSessionProfile();
  });
  afterEach(() => vi.unstubAllEnvs());

  it("refuses to run outside an engagement", () => {
    vi.stubEnv("DECEPTICON_ENGAGEMENT", "");
    const messages: string[] = [];
    scan.execute("10.0.0.5", ctxWith(messages));
    expect(messages[0]).toMatch(/engagement/i);
  });

  it("submits a composed scan prompt for the agent", () => {
    const messages: string[] = [];
    const submitted: string[] = [];
    scan.execute("10.0.0.5 --ports 80,443", ctxWith(messages, submitted));
    expect(messages[0]).toContain("Scan queued");
    expect(submitted).toHaveLength(1);
    expect(submitted[0]).toContain("10.0.0.5");
    expect(submitted[0]).toContain("'80,443'");
  });

  it("sweep means mass-scan semantics", () => {
    const submitted: string[] = [];
    sweep.execute("10.0.0.0/24", ctxWith([], submitted));
    expect(submitted[0]).toContain("mass_scan");
    expect(submitted[0]).toContain("Sweep");
  });

  it("shows usage on bad arguments without submitting", () => {
    const messages: string[] = [];
    const submitted: string[] = [];
    scan.execute("--ports 80", ctxWith(messages, submitted));
    expect(submitted).toHaveLength(0);
    expect(messages[0]).toMatch(/no targets/);
  });
});
