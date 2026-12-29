import React from "react";
import { render } from "ink-testing-library";
import { describe, expect, it, vi } from "vitest";
import type { AgentEvent } from "../types.js";

const fixture = vi.hoisted(() => ({
  events: [] as AgentEvent[],
  assistantId: "decepticon", activeAgent: null, activeQuestion: null,
  runState: "idle", isRestoring: false, queuedMessage: null, queuedMessages: [],
  pendingTool: null, streamingText: "", streamStats: null, error: null,
  runtimeStatus: null, budgetUsage: null,
  addSystemEvent: vi.fn(), clearEvents: vi.fn(), submit: vi.fn(),
  selectAssistant: vi.fn(), mutateWorkspace: vi.fn(), resume: vi.fn(),
  interrupt: vi.fn(), cancel: vi.fn(), clearQueuedMessage: vi.fn(),
  enqueue: vi.fn(), clearError: vi.fn(), answerQuestion: vi.fn(),
}));
vi.mock("../hooks/useAgent.js", () => ({ useAgent: () => fixture }));
vi.mock("../hooks/useBlueNotifications.js", () => ({ useBlueNotifications: () => ({ status: "idle", unreadCount: 0 }) }));
vi.mock("../hooks/useOpplan.js", () => ({ useOpplan: () => null }));
vi.mock("../hooks/useGlobalKeybindings.js", () => ({ useGlobalKeybindings: () => {} }));
vi.mock("../hooks/useServiceStatus.js", () => ({ useServiceStatus: () => "connected" }));
vi.mock("../hooks/useLocalCommands.js", () => ({ useLocalCommands: () => ({ picker: null, setPicker: vi.fn(), runLocalCommand: vi.fn(), openSessions: vi.fn() }) }));
vi.mock("../hooks/useTerminalSize.js", () => ({ useTerminalSize: () => ({ columns: 120, rows: 60 }) }));
vi.mock("../terminal/TerminalUI.js", () => ({ useTerminalUI: () => ({ mode: "inline", mouse: false }), useMouseTarget: () => {} }));
vi.mock("../components/Banner.js", () => ({ Banner: () => null }));
vi.mock("../components/Prompt.js", () => ({ Prompt: () => null }));
vi.mock("../components/ActivityIndicator.js", () => ({ ActivityIndicator: () => null }));
vi.mock("../components/SessionFooter.js", () => ({ SessionFooter: () => null }));

import { AppStateProvider } from "../state/AppState.js";
import { REPL } from "./REPL.js";

function event(id: string, timestamp: number, type: AgentEvent["type"], sessionId: string, content = ""): AgentEvent {
  return { id, timestamp, type, sessionId, subagent: "recon", content, status: "success" };
}

function view() {
  return <AppStateProvider><REPL /></AppStateProvider>;
}

describe("completed delegated output", () => {
  it.each(["a", "b"])("prints each session once when %s completes first", async first => {
    const initial = [
      event("start-a", 1, "subagent_start", "a", "LOCAL-A"),
      event("start-b", 2, "subagent_start", "b", "LOCAL-B"),
      event("message-a", 3, "ai_message", "a", "MESSAGE-A"),
      event("message-b", 4, "ai_message", "b", "MESSAGE-B"),
    ];
    fixture.events = initial;
    const app = render(view());
    try {
      await vi.waitFor(() => expect(app.lastFrame()).toContain("MESSAGE-B"));
      fixture.events = [...initial, event(`end-${first}`, 5, "subagent_end", first)];
      app.rerender(view());
      await vi.waitFor(() => expect(app.lastFrame()).toContain("Done ("));
      const second = first === "a" ? "b" : "a";
      fixture.events = [...fixture.events, event(`end-${second}`, 6, "subagent_end", second)];
      app.rerender(view());
      await vi.waitFor(() => {
        // The test renderer emits cumulative static output in each frame.
        const output = app.lastFrame() ?? "";
        expect(output.match(/Done \(/g)).toHaveLength(2);
        expect(output.match(/MESSAGE-A/g)).toHaveLength(1);
        expect(output.match(/MESSAGE-B/g)).toHaveLength(1);
        expect(output.indexOf(`MESSAGE-${first.toUpperCase()}`)).toBeLessThan(
          output.indexOf(`MESSAGE-${second.toUpperCase()}`),
        );
      });
    } finally {
      app.unmount();
    }
  });
});
