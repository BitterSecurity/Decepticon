import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { useEffect, useState } from "react";
import { Box, Text, useInput } from "ink";
import { render } from "ink-testing-library";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { CommandPicker } from "../components/CommandPicker.js";
import { useLocalCommands } from "../hooks/useLocalCommands.js";
import type { BlueNotification, BlueReviewState } from "../hooks/useBlueNotifications.js";
import blueCommand from "./blue.js";
import { groupBlueTimeline, reviewBlueInbox } from "./blueInbox.js";
import { localCommands } from "./local.js";

let stateDir: string;
beforeEach(() => {
  stateDir = mkdtempSync(join(tmpdir(), "blue-inbox-test-"));
  vi.stubEnv("DECEPTICON_STATE_DIR", stateDir);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "review");
  vi.stubEnv("DECEPTICON_WORKSPACE_PATH", "/workspace/review");
  vi.stubEnv("BLUE_SENSOR_URL", "http://127.0.0.1:18081");
});
afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  rmSync(stateDir, { recursive: true, force: true });
});

const notices: BlueNotification[] = [
  { seq: 5, kind: "assessment", payload: { id: "incident-a", analysis: "Review pending." } },
  { seq: 4, kind: "coverage_restored", payload: { id: "collector" } },
  { seq: 1, kind: "detected", payload: { id: "incident-a", severity: "high", rule_id: "policy-drift" } },
  { seq: 3, kind: "watch_alert", payload: { id: "incident-b", severity: "low" } },
  { seq: 2, kind: "coverage_gap", payload: { id: "collector" } },
];

it("groups by identity and kind, sorts by latest activity, and keeps last known severity", () => {
  const groups = groupBlueTimeline([...notices, { seq: 6, kind: "watch_error", payload: { id: "incident-a" } }]);
  expect(groups.map((group) => [group.id, group.type, group.entries.map(({ seq }) => seq)])).toEqual([
    ["incident-a", "watch", [6]], ["incident-a", "incident", [1, 5]], ["collector", "coverage", [2, 4]], ["incident-b", "incident", [3]],
  ]);
  expect(groups[1]).toMatchObject({ severity: "high", rule: "policy-drift" });
});

const ALERTS = localCommands.find(({ name }) => name === "alerts")!;
const noDispatch = () => { throw new Error("Review must not dispatch a model or run."); };
function Fixture({ state, onReady }: { state: BlueReviewState; onReady?: (picker: boolean) => void }) {
  const [messages, setMessages] = useState<string[]>([]);
  const addSystemEvent = (message: string) => setMessages((previous) => [...previous.slice(-2), message]);
  const local = useLocalCommands({ agent: { addSystemEvent } as Parameters<typeof useLocalCommands>[0]["agent"],
    blue: state, connection: "connected", onSessionSelected: noDispatch });
  useInput((input) => {
    if (local.picker) return;
    const context = { addSystemEvent, runLocalCommand: local.runLocalCommand, submit: noDispatch, resume: noDispatch,
      clearEvents: noDispatch, exit: noDispatch };
    if (input === "i") void blueCommand.execute("inbox", context);
    if (input === "a") void ALERTS.execute("incident-a", context);
    if (input === "b") void blueCommand.execute("bookmark incident-a", context);
    if (input === "s") void blueCommand.execute("bookmarks", context);
  });
  // A frame can be visible before Ink's input effects subscribe. Child effects
  // run before this parent effect, including when a new picker mounts.
  useEffect(() => { onReady?.(Boolean(local.picker)); }, [onReady, local.picker]);
  return <Box flexDirection="column">
    {messages.map((message, index) => <Text key={index}>{message}</Text>)}
    {local.picker && <CommandPicker request={local.picker} onClose={() => local.setPicker(null)} onError={addSystemEvent} />}
  </Box>;
}

const blueState: BlueReviewState = { status: "connected", notifications: notices, unreadCount: 5, lastSequence: 5,
  collectorStatus: "healthy", aiStatus: "healthy", error: null, acknowledge: () => {} };

it.skipIf(process.platform === "win32")("drives the inbox picker, a grouped timeline, and a saved incident after reopening", async () => {
  const fetchFixture = vi.fn(async () => new Response(JSON.stringify({ latest_seq: 0, collector_available: true })));
  vi.stubGlobal("fetch", fetchFixture);
  const ready = vi.fn();
  const first = render(<Fixture state={blueState} onReady={ready} />);
  try {
    await vi.waitFor(() => expect(ready).toHaveBeenLastCalledWith(false));
    first.stdin.write("i");
    await vi.waitFor(() => expect(first.lastFrame()).toContain("Blue incident inbox"));
    expect(first.lastFrame()).toContain("HIGH · policy-drift");
    expect(first.lastFrame()).toContain("Coverage · coverage restored");
    await vi.waitFor(() => expect(ready).toHaveBeenLastCalledWith(true));
    first.stdin.write("\r");
    await vi.waitFor(() => expect(first.lastFrame()).toContain("Review pending."));
    const frame = first.lastFrame() ?? "";
    expect(frame).toContain("#1 · detected");
    expect(frame.indexOf("#1 · detected")).toBeLessThan(frame.indexOf("#5 · assessment"));
    await vi.waitFor(() => expect(ready).toHaveBeenLastCalledWith(false));
    first.stdin.write("b");
    await vi.waitFor(() => expect(first.lastFrame()).toContain("Blue bookmark saved: incident-a."));
    expect(fetchFixture.mock.calls).toEqual([["http://127.0.0.1:18081/metrics", expect.objectContaining({ redirect: "error" })]]);
  } finally { first.unmount(); }

  ready.mockClear();
  const reopened = render(<Fixture state={{ ...blueState, status: "disconnected", notifications: [] }} onReady={ready} />);
  try {
    await vi.waitFor(() => expect(ready).toHaveBeenLastCalledWith(false));
    reopened.stdin.write("s");
    await vi.waitFor(() => expect(reopened.lastFrame()).toContain("Blue bookmarks"));
    expect(reopened.lastFrame()).toContain("incident-a · timeline not retained");
    await vi.waitFor(() => expect(ready).toHaveBeenLastCalledWith(true));
    reopened.stdin.write("\r");
    await vi.waitFor(() => expect(reopened.lastFrame()).toContain("No retained timeline details"));
    expect(fetchFixture).toHaveBeenCalledOnce();
  } finally { reopened.unmount(); }
});

it("keeps the incident inbox available when Windows bookmarks are unavailable", () => {
  const descriptor = Object.getOwnPropertyDescriptor(process, "platform")!;
  try {
    Object.defineProperty(process, "platform", { ...descriptor, value: "win32" });
    const messages: string[] = [];
    const openPicker = vi.fn();
    reviewBlueInbox("inbox incident-a", {
      blue: blueState, addSystemEvent: (message) => messages.push(message), openPicker,
    });
    expect(messages.join("\n")).toContain("private ownership cannot be verified");
    expect(messages.join("\n")).toContain("Review pending.");
    expect(messages.join("\n")).not.toContain("/blue bookmark incident-a");
    expect(() => reviewBlueInbox("bookmark incident-a", {
      blue: blueState, addSystemEvent: (message) => messages.push(message), openPicker,
    })).toThrow("private ownership cannot be verified");
  } finally {
    Object.defineProperty(process, "platform", descriptor);
  }
});

it("bounds the /alerts timeline and reports disconnected and unknown collection separately from emptiness", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 503 })));
  const updates: BlueNotification[] = Array.from({ length: 10 }, (_, n) => ({ seq: n + 1, kind: "assessment",
    payload: { id: "incident-a", analysis: `review step ${n + 1}` } }));
  const view = render(<Fixture state={{ ...blueState, status: "disconnected", notifications: updates }} />);
  try {
    await vi.waitFor(() => expect(view.lastFrame()).toBeDefined());
    view.stdin.write("a");
    await vi.waitFor(() => expect(view.lastFrame()).toContain("Showing the latest 8 of 10 retained updates"));
    expect(view.lastFrame()).toContain("#3 · assessment");
    expect(view.lastFrame()).toContain("#10 · assessment");
    expect(view.lastFrame()).not.toContain("#2 · assessment");
    expect(view.lastFrame()).toContain("Blue monitor: disconnected");
    expect(view.lastFrame()).toContain("Sensor: unavailable · Collector: unknown");
  } finally { view.unmount(); }

  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ latest_seq: 0 }))));
  const empty = render(<Fixture state={{ ...blueState, notifications: [] }} />);
  try {
    await vi.waitFor(() => expect(empty.lastFrame()).toBeDefined());
    empty.stdin.write("i");
    await vi.waitFor(() => expect(empty.lastFrame()).toContain("No Blue updates in the retained timeline"));
    expect(empty.lastFrame()).toContain("Blue monitor: connected · Sensor: connected · Collector: unknown");
    expect(empty.lastFrame()).toContain("Coverage may be incomplete");
  } finally { empty.unmount(); }
});
