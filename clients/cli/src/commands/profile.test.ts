import { describe, expect, it } from "vitest";
import profile, {
  getSessionProfile,
  isScanProfile,
  profileDirective,
  resetSessionProfile,
  setSessionProfile,
} from "./profile.js";
import type { CommandContext } from "./types.js";

function ctxWith(messages: string[]): CommandContext {
  return { addSystemEvent: (message) => { messages.push(message); }, clearEvents: () => {}, submit: () => {}, resume: () => {}, exit: () => {} };
}

describe("scan profile session state", () => {
  it("defaults to standard and resets", () => {
    resetSessionProfile();
    expect(getSessionProfile()).toBe("standard");
    setSessionProfile("unrestricted");
    expect(getSessionProfile()).toBe("unrestricted");
    resetSessionProfile();
    expect(getSessionProfile()).toBe("standard");
  });

  it("validates profile names", () => {
    expect(isScanProfile("unrestricted")).toBe(true);
    expect(isScanProfile("UNRESTRICTED")).toBe(false);
    expect(isScanProfile("off")).toBe(false);
  });

  it("shows the current profile without arguments", () => {
    resetSessionProfile();
    const messages: string[] = [];
    profile.execute("", ctxWith(messages));
    expect(messages[0]).toContain("standard");
    expect(messages.join("\n")).toContain("unrestricted");
  });

  it("rejects unknown profiles without changing state", () => {
    resetSessionProfile();
    const messages: string[] = [];
    profile.execute("yolo", ctxWith(messages));
    expect(messages[0]).toMatch(/Unknown profile/);
    expect(getSessionProfile()).toBe("standard");
  });

  it("sets a known profile", () => {
    resetSessionProfile();
    const messages: string[] = [];
    profile.execute("unrestricted", ctxWith(messages));
    expect(messages[0]).toContain("unrestricted");
    expect(getSessionProfile()).toBe("unrestricted");
    resetSessionProfile();
  });

  it("composes directives only for non-standard profiles", () => {
    expect(profileDirective("standard")).toBeNull();
    expect(profileDirective("unrestricted")).toContain('profile="unrestricted"');
    expect(profileDirective("strict")).toContain("strict");
  });
});
