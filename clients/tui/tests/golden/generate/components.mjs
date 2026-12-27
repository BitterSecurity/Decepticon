// Records the Ink client's components. Copy into clients/cli of an installed
// checkout that has dist/, then:
//   DECEPTICON_VERSION=v1 FORCE_COLOR=3 FORCE_HYPERLINK=0 node components.mjs [random cases=260] [seed=3] > components.json
import React from "react";
import chalk from "chalk";
import { renderToString } from "ink";

import { render } from "ink-testing-library";
import { EventItem } from "./dist/components/EventItem.js";
import { ActivityIndicator } from "./dist/components/ActivityIndicator.js";
import { Banner } from "./dist/components/Banner.js";
import { BudgetFooter } from "./dist/components/BudgetFooter.js";
import { ObjectiveList } from "./dist/components/ObjectiveList.js";
import { OpplanStatus } from "./dist/components/OpplanStatus.js";
import { RuntimeFooter } from "./dist/components/RuntimeFooter.js";
import { SessionFooter } from "./dist/components/SessionFooter.js";
import { TranscriptPager } from "./dist/components/TranscriptPager.js";
import { AgentSessionGroup } from "./dist/components/agents/AgentSessionGroup.js";
import { CoordinatorPanel } from "./dist/components/agents/CoordinatorPanel.js";
import { AIMessage } from "./dist/components/messages/AIMessage.js";
import { ErrorMessage } from "./dist/components/messages/ErrorMessage.js";
import { PendingToolMessage } from "./dist/components/messages/PendingToolMessage.js";
import { ToolGroupSummary } from "./dist/components/messages/ToolGroupSummary.js";
import { ExpandOutputProvider } from "./dist/components/shell/ExpandOutputContext.js";
import { ScreenProvider } from "./dist/components/shell/ScreenContext.js";

const count = Number(process.argv[2] ?? 260);
let seed = Number(process.argv[3] ?? 3);
const NOW = 1_700_000_100_000;
Date.now = () => NOW;
chalk.level = 3;
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const some = (max, make) => Array.from({ length: int(max + 1) }, make);
const maybe = (part, value) => (chance(part) ? value() : undefined);

const line = () => pick([
  "", "ok", "  two  spaces", "22/tcp open  ssh  OpenSSH 8.9", "한글 출력", "🙂 done", "x".repeat(70), "word ".repeat(20).trim(), "\tтаб", "\x1b[31mred\x1b[0m text",
  "**bold** `code`", "- item", "# Heading", "a \"quoted\" string", "[ERROR] failed", "[IDLE]", "[cwd: /tmp]", "function f() {", "}", "    return 1;", "\r",
]);
const lines = (max) => Array.from({ length: 1 + int(max) }, line).join("\n");
const path = () => pick(["/workspace/recon/nmap.txt", "/etc/passwd", "/workspace", "notes.md", "/skills/recon/scan/SKILL.md", "", "/a/b/c/d/e/f.rs"]);
const strange = () => pick([null, 0, 3, true, "", "text", "x".repeat(300), ["a", 1], { k: "v" }, 1.5, "line\nbreak"]);
const edit = () => {
  const before = some(12, () => pick(["a", "b", "c", "d\r", "", "long ".repeat(30)]));
  const after = before.flatMap((text) => (chance(0.2) ? [] : chance(0.2) ? [text, pick(["a", "b", "new"])] : [text]));
  const end = () => pick(["", "\n"]);
  return [before.join("\n") + end(), after.join("\n") + end()];
};
const ARGS = {
  read_file: () => ({ file_path: path(), offset: maybe(0.4, () => int(200)), limit: maybe(0.4, () => pick([100, 20])) }),
  write_file: () => ({ file_path: path(), content: line() }),
  edit_file: () => { const [old_string, new_string] = edit(); return { file_path: path(), old_string, new_string }; },
  ls: () => ({ path: maybe(0.7, path) }),
  glob: () => ({ pattern: "**/*.py", path: maybe(0.6, path) }),
  grep: () => ({ pattern: "TODO|FIXME", path: maybe(0.5, path), glob: maybe(0.5, () => "*.ts") }),
  execute: () => ({ command: pick(["ls -la", "nmap ".repeat(30)]) }),
  write_todos: () => ({ todos: pick([[], "bad", some(5, () => pick([
    { content: line(), status: pick(["pending", "in_progress", "completed"]) }, { content: "no status" }, { content: null, status: "pending" }, { status: "pending" }, "text",
  ]))]) }),
  ask_user_question: () => ({ question: "?" }),
  load_skill: () => ({ skill_path: pick(["/skills/recon/scan/SKILL.md", "plain", ""]), include_siblings: maybe(0.5, () => true) }),
  find_skill: () => ({ query: maybe(0.3, () => "ports"), subdomain: maybe(0.3, () => "web"), mitre_id: maybe(0.3, () => "T1046"), tag: maybe(0.3, () => ""), tactic_id: "TA0043" }),
  traverse: () => ({ from_path: pick(["/skills/recon/scan", "one", "a/", undefined]) }),
  add_objective: () => ({ title: "t" }),
  ops_start: () => ({ workload: "ad", nested: strange(), other: strange(), more: strange() }),
  "": () => ({}),
};
const envelope = () => pick([
  JSON.stringify({ is_error: true, tool: "Bash", cause: line() || "cause", recovery: maybe(0.6, () => "try again ".repeat(1 + int(20))) }),
  JSON.stringify({ is_error: true, tool: "Bash", cause: "long ".repeat(400) }),
  JSON.stringify({ is_error: true, tool: 5, cause: "x" }), '{"state":"running"}',
  `<untrusted_tool_output> origin="web.example" risk=high\n${lines(12)}\n</untrusted_tool_output>`,
  `<untrusted_tool_output>\n${lines(3)}\n</untrusted_tool_output>`,
]);
const content = () => (chance(0.2) ? envelope() : lines(pick([2, 6, 15])));
let ids = 0;
const event = (tool) => {
  const type = tool ? "tool_result" : pick(["user", "tool_result", "tool_result", "tool_result", "tool_result", "bash_result", "bash_result", "ai_message", "delegate", "system", "ask_user_question", "ask_user_answer", "background_complete", "subagent_start"]);
  const item = { id: `e${ids++}`, type, content: content(), timestamp: NOW };
  if (type === "tool_result") {
    item.toolName = tool ?? pick(Object.keys(ARGS));
    item.toolArgs = maybe(0.95, ARGS[item.toolName]);
    item.status = maybe(0.8, () => pick(["success", "success", "error"]));
  }
  if (type === "bash_result") {
    item.toolArgs = { command: pick(["ls", "ok", "nmap -sV ".repeat(12)]) };
    item.status = pick(["success", "error"]);
    if (chance(0.4)) item.content = pick(["[IDLE] x", "[TIMEOUT] y", "[ERROR]", "", "  \n"]) + `\n${lines(pick([3, 30, 260]))}`;
    if (chance(0.5)) item.content += pick(["\n[cwd: /workspace/a]\n", "[cwd: x][cwd: y] ", " [cwd: ]"]);
  }
  if (type === "delegate") item.subagent = maybe(0.8, () => pick(["recon", "exploit"]));
  if (type === "ask_user_question") Object.assign(item, { sourceId: "q", header: pick(["", "Scope"]), question: line() || "?", options: some(3, () => ({ label: "Yes", description: line() })), multiSelect: false, allowOther: true });
  if (type === "background_complete") Object.assign(item, { command: maybe(0.7, () => "nmap -sV"), session: maybe(0.7, () => "scan"), exitCode: pick([0, 1, null]), elapsed: maybe(0.7, () => pick([12.34, 0, 5.25, 1.05])) });
  if (type === "user" && chance(0.15)) item.content = "z".repeat(10_050);
  return item;
};
const objective = (_, index) => ({ id: `OBJ-${index}`, title: line() || "title", phase: "recon", status: pick(["completed", "in-progress", "blocked", "pending", "other"]), priority: 1 });
const runtime = () => ({
  agent: pick(["", "recon"]), route: "auth/route-a", servedModel: maybe(0.5, () => pick(["served-b", ""])), effort: pick(["low", "provider default"]), contextTokens: pick([null, 0, 120, 4091, 1234567]),
  contextWindow: maybe(0.5, () => pick([200000, 1000, 0])), estimated: chance(0.5), autocompact: pick(["auto", 4096]), compaction: pick(["not checked", "checking", "checked", "skipped"]), fallbackAttempt: pick([0, 0, 2]),
});
const budget = () => pick([null, { spent: 0.35, cap: 0.5, pct: 70 }, { spent: 12, cap: 100, pct: 12 }]);
const session = (events, id) => {
  const status = pick(["running", "completed", "error"]);
  return {
    id, agent: pick(["recon", "exploit", "ad_operator", "soundwave"]), description: lines(4), startEventId: "s", eventIds: events.filter(() => chance(0.8)).map((item) => item.id), toolCount: int(4),
    startTime: NOW - pick([500, 12_000, 700_000]), endTime: status === "running" ? undefined : NOW - 100, status,
  };
};
const state = () => pick(["idle", "connecting", "streaming", "paused"]);

const COMPONENTS = {
  event: { props: () => ({ event: event() }), weight: 12, type: EventItem },
  edit: { props: () => ({ event: event("edit_file") }), weight: 2, type: EventItem },
  unknown: { props: () => ({ event: event("ops_start") }), weight: 1, type: EventItem },
  sessions: {
    weight: 3, type: ({ session, events }) => React.createElement(ScreenProvider, { value: "transcript" }, React.createElement(AgentSessionGroup, { session, events, screen: "transcript" })),
    props: () => { const events = some(9, () => event()); return { events, session: session(events, "a") }; },
  },
  coordinator: { weight: 3, type: CoordinatorPanel, props: () => { const events = chance(0.5) ? some(12, () => event()) : Array.from({ length: 12 }, () => event("execute")); return { events, sessions: [session(events, "a"), session(events, "b")] }; } },
  opplan: { weight: 1, type: OpplanStatus, props: () => ({ opplan: { engagement: "", objectives: some(11, objective) } }) },
  objectives: { weight: 0.5, type: ObjectiveList, props: () => ({ objectives: some(4, objective) }) },
  footer: { weight: 2, type: SessionFooter, props: () => ({ assistantId: pick(["decepticon", "soundwave", "autobot", "decepticon_intake"]), activeAgent: pick([null, "ad_operator"]), engagement: pick(["", "fixture"]), model: pick(["", "auth/model"]), runState: state(), runtime: chance(0.7) ? runtime() : null, budget: budget() }) },
  runtime: { weight: 0.5, type: RuntimeFooter, props: () => ({ status: runtime() }) },
  budget: { weight: 0.3, type: BudgetFooter, props: () => ({ usage: budget() }) },
  streaming: { weight: 0.5, type: AIMessage, props: () => ({ content: lines(5), streaming: true }) },
  error: { weight: 1.5, type: ErrorMessage, props: () => ({ content: chance(0.6) ? envelope() : chance(0.5) ? "e".repeat(1200) : content() }) },
  pending: { weight: 0.5, type: PendingToolMessage, props: () => ({ tool: { name: "nmap", args: pick([{}, { target: "10.0.0.1", ports: [1, 2] }, { command: "a\n\tb".repeat(40) }, { a: null, b: { c: 1 } }]) } }) },
  group: { weight: 0.5, type: ToolGroupSummary, props: () => ({ group: { type: "group", searchCount: int(3), readCount: 1 + int(2) } }) },
  pager: { weight: 1, type: TranscriptPager, props: () => ({ events: some(5, () => event()), modalActive: true }) },
};
const total = Object.values(COMPONENTS).reduce((sum, item) => sum + item.weight, 0);
const choose = () => {
  let at = random() * total;
  return Object.keys(COMPONENTS).find((name) => (at -= COMPONENTS[name].weight) < 0) ?? "event";
};

const cases = [];
const record = (component, columns, look, props) => {
  process.stdout.columns = columns; // read by renderMarkdown and the pager
  const node = React.createElement(ScreenProvider, { value: look.screen }, React.createElement(ExpandOutputProvider, { value: look.expanded }, React.createElement(COMPONENTS[component].type, props)));
  cases.push({ component, columns, look, props, output: renderToString(node, { columns }) });
};
COMPONENTS.banner = { type: Banner };
record("banner", 40, { screen: "prompt", expanded: false }, {});
while (cases.length < count) {
  const component = choose();
  record(component, pick([30, 60, 80, 120]), { screen: pick(["prompt", "transcript"]), expanded: chance(0.2) }, COMPONENTS[component].props());
}

// Animation frames, advanced by hand.
const ticks = [];
let tick;
const { setInterval, clearInterval } = globalThis;
globalThis.setInterval = (callback, ms) => (ms === 150 ? ((tick = callback), 0) : setInterval(callback, ms));
globalThis.clearInterval = (timer) => (timer === 0 ? undefined : clearInterval(timer));
for (const props of [
  { runState: "streaming", assistantId: "decepticon", streamStats: { startTime: NOW - 75_000, totalTokens: 5321, promptTokens: 0, completionTokens: 0 } },
  { runState: "connecting", assistantId: "soundwave", streamStats: null },
  { runState: "streaming", assistantId: "autobot", streamStats: { startTime: NOW - 5_900, totalTokens: 7, promptTokens: 0, completionTokens: 0 } },
  { runState: "paused", streamStats: null },
  { runState: "idle", streamStats: null },
]) {
  tick = undefined;
  const view = render(React.createElement(ActivityIndicator, props));
  const settle = () => new Promise((resolve) => setTimeout(resolve, 60));
  await settle();
  const frames = [view.lastFrame()];
  for (let index = 0; tick && index < 24; index++) { tick(); await settle(); frames.push(view.lastFrame()); }
  view.unmount();
  ticks.push({ props, frames });
}
process.stdout.write(`{"now":${NOW},"cases":[\n${cases.map((item) => JSON.stringify(item)).join(",\n")}\n],"activity":[\n${ticks.map((item) => JSON.stringify(item)).join(",\n")}\n]}\n`);
process.exit(0);
