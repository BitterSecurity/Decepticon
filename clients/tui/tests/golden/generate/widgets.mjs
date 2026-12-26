// Records how the Ink client's prompt, pickers and conversation react to keys
// and mouse events. Copy into clients/cli of an installed checkout that has
// dist/, then:
//   NODE_ENV=production DECEPTICON_VERSION=v1 FORCE_COLOR=3 FORCE_HYPERLINK=0 node widgets.mjs [cases=200] [seed=5] > widgets.json
import { EventEmitter } from "node:events";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import React from "react";
import chalk from "chalk";
import { Box, Text, render, useInput } from "ink";
import { ThemeProvider, defaultTheme, extendTheme } from "@inkjs/ui";
import { CommandPicker } from "./dist/components/CommandPicker.js";
import { ConversationViewport } from "./dist/components/ConversationViewport.js";
import { Prompt } from "./dist/components/Prompt.js";
import { QuestionPicker } from "./dist/components/QuestionPicker.js";
import { composerPath } from "./dist/components/composerStorage.js";
import { nextWord, previousWord } from "./dist/components/composerWords.js";
import { TerminalUIProvider } from "./dist/terminal/TerminalUI.js";
import { terminalInput } from "./dist/terminal/mouse.js";
import { PALETTE } from "./dist/utils/theme.js";

const count = Number(process.argv[2] ?? 200);
let seed = Number(process.argv[3] ?? 5);
chalk.level = 3;
const NOW = 1_700_000_100_000;
Date.now = () => NOW;
const h = React.createElement;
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

const write = process.stdout.write.bind(process.stdout);
let actions = [];
process.stdout.write = (chunk) => {
  const copied = /^\x1b\]52;c;(.*)\x07$/s.exec(String(chunk));
  if (copied) actions.push(["copy", Buffer.from(copied[1], "base64").toString()]);
  return true;
};
const terminal = () => Object.assign(new PassThrough(), { isTTY: true, isRaw: true, setRawMode() {}, ref() {}, unref() {} });
class Stdout extends EventEmitter {
  frame = "";
  constructor(columns, rows) { super(); this.columns = columns; this.rows = rows; }
  write(frame) { this.frame = frame; }
}
const settle = async (time = 12) => {
  await new Promise((resolve) => setTimeout(resolve, time));
  for (let turn = 0; turn < 12; turn++) await new Promise((resolve) => setImmediate(resolve));
};
const mount = (columns, rows, node) => {
  const stdin = terminal(); const { input, dispose } = terminalInput(stdin); const stdout = new Stdout(columns, rows);
  process.stdout.columns = columns; // read by renderMarkdown
  const app = render(node, { stdin: input, stdout, stderr: new Stdout(columns, rows), debug: true, exitOnCtrlC: false, patchConsole: false });
  // A trailing escape is held back for 25 ms.
  const send = async (data) => { stdin.write(data); await settle(/\x1b[^\x1b]*$/.test(data) ? 45 : 12); };
  const close = async () => { app.unmount(); await settle(); dispose(); };
  return { send, stdout, app, close };
};

const SEQUENCES = ["\r", "\n", "\t", "\b", "\x7f", "\x1b", " ", "?", "/", "a", "Z", "7", "é", "한", "👩‍💻", "word", "Two words", "\x1b\r", "\x1b\x7f", "\x1b\b", "\x1b ", "\x1b\x1b", "\x1bb", "\x1bf", "\x1bd", "\x1bp", "\x1bP", "\x1b5",
  ..."abcdefghiklmnopqrstuvwxyz".split("").map((letter) => String.fromCharCode(letter.charCodeAt(0) - 96)), "\x00", "\x1c", "\x1d", "\x1e", "\x1f",
  ..."ABCDEFHPQRSZabcdeMX".split("").flatMap((letter) => [`\x1b[${letter}`, `\x1bO${letter}`, `\x1b[1;5${letter}`, `\x1b[1;2${letter}`, `\x1b[1;3${letter}`, `\x1b\x1b[${letter}`]),
  ...[1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 15, 17, 24, 25].flatMap((code) => [`\x1b[${code}~`, `\x1b[${code};5~`, `\x1b[${code};2~`, `\x1b[${code}$`, `\x1b[${code}^`]),
  "\x1b[[A", "\x1b[[E", "\x1b[[5~", "\x1b[200~", "\x1b[201~", "\x1b[27;2;13~", "\x1b[13;2u", "\x1b[27u", "\x1b[9u", "\x1b[127u", "\x1b[127;5u", "\x1b[8;3u", "\x1b[97u", "\x1b[97;5u", "\x1b[97;2;65u", "\x1b[97;3u", "\x1b[3;5u", "\x1b[13;1:3u", "\x1b[97;1:3u", "\x1b[1;5:1C",
  "\x1b[3;1:1~", "\x1b[3;5:2~", "\x1b[57358u", "\x1b[57399u", "\x1b[57376;5u", "\x1b[32;2u", "\x1b[99;5u", "\x1b[1114112u", "\x1b[55296u", "\x1b[97;65u", "\x1b[97;129u", "\x1b[97;9u", "\x1b[97;1;104:105u", "\x1b[13;1;65u", "\x1b[E", "\x1bOM", "\x1b[1;5F", "\x1b[1;5H", "\x1b[12;3R", "\x1b[?1u", "\x1b[1;4Z", "\x1b[1;9A", "\x1bO@", "\x1b[I", "\x1b]0;t\x07"];

// Every key sequence, alone and joined with others.
const KEYS = ["upArrow", "downArrow", "leftArrow", "rightArrow", "pageUp", "pageDown", "home", "end", "return", "escape", "ctrl", "shift", "tab", "backspace", "delete", "meta"];
let heard = [];
function Listener() {
  useInput((input, key) => { heard.push([input, KEYS.filter((name) => key[name]).join(" ")]); });
  return h(Text, null, "");
}
// Ink fails on an unknown key with Ctrl, so those are left out.
let crashed = false;
process.on("uncaughtException", () => { crashed = true; });
const CRASHES = new Set();
const keys = [];
{
  const samples = [...SEQUENCES, ...Array.from({ length: 200 }, () => Array.from({ length: 2 + int(4) }, () => pick(SEQUENCES)).join(""))];
  for (const sample of samples) {
    const { send, close } = mount(80, 24, h(Listener)); await settle();
    heard = []; crashed = false;
    await send(sample);
    if (crashed) CRASHES.add(sample); else keys.push([sample, heard]);
    await close();
  }
}

const TEXTS = ["src/foo.ts --flag=1 don't stop", "한글 단어와 English mixed日本語の文章です。中文分词测试", "ภาษาไทยไม่มีช่องว่าง", "a_b-c.d,e:f;1,234.5 3.14", "👩‍💻 emoji 🙂text é́ x", "  \n\tlines\nof text ", "ລາວ ខ្មែរ မြန်မာ", "Привет, мир! שלום עולם مرحبا"];
// Kana runs, Thai next to other scripts, and marks after Hangul or Han are split
// differently by the Rust segmenter; only the sentences above cover the first two.
const LETTERS = [..."aZé½²٣１ω'’.,:;_- \n😀🇰🇷한中ש\"״", "e\u0301", "co\u00adop", "שׁ", "don't", "3.14", "ab", "中文"];
TEXTS.push(...Array.from({ length: 150 }, () => Array.from({ length: 3 + int(12) }, () => pick(LETTERS)).join("")));
const words = TEXTS.map((text) => {
  const positions = [...text].reduce((all, char) => [...all, all.at(-1) + char.length], [0]);
  return { text, positions: positions.map((at) => [at, previousWord(text, at), nextWord(text, at)]) };
});

const mouse = (columns, rows) => {
  const button = pick([0, 0, 0, 0, 0, 2, 32, 34, 64, 65, 4, 8, 16]);
  return `\x1b[<${button};${1 + int(chance(0.6) ? 20 : columns)};${1 + int(rows)}${chance(0.3) ? "m" : "M"}`;
};
const LINE = ["ok", "plain text here", "22/tcp open ssh", "한글 출력 🙂 done", "x".repeat(70), "**bold** and `code`", "- item", "word ".repeat(20).trim(), ""];
let ids = 0;
const event = () => {
  const type = pick(["user", "ai_message", "system", "tool_result", "tool_result", "bash_result", "subagent_start"]);
  const item = { id: `e${ids++}`, type, content: Array.from({ length: 1 + int(pick([3, 14])) }, () => pick(LINE)).join("\n"), timestamp: NOW };
  if (chance(0.15)) item.content = `<untrusted_tool_output> origin="web.example" risk=high\n${item.content}\n</untrusted_tool_output>`;
  if (type === "tool_result") Object.assign(item, { toolName: pick(["ls", "nmap", ""]), toolArgs: { path: "/workspace" }, status: "success" });
  if (type === "bash_result") Object.assign(item, { toolArgs: { command: "ls" }, status: "success" });
  return item;
};
const act = (name) => (value) => { actions.push([name, value ?? null]); };

const WIDGETS = {
  prompt: {
    keys: [...SEQUENCES.filter((key) => !CRASHES.has(key) && key !== "\x07"), "/mo", "/", "\x1b[A", "\x1b[A", "\x1b[B", "\r", "\r", "\t", "한글 text", "two\nlines", "line one\\", "ab\x7fc", "x".repeat(60), "\x12", "\x15", "\x17", "\x19", "\x1f", "\x1b[200~pasted\r\ntext\x1b[33m\x1b[201~", "/help", "/plan ", "/tui f", "?"],
    props: () => ({ runState: pick(["idle", "streaming"]), queued: pick([null, null, "waiting message"]) }),
    node: ({ runState, queued }) => h(Prompt, { hideStatus: true, runState, queuedMessage: queued, engagement: "e", onSubmit: act("submit"), onEditQueue: act("queue"), onModalChange: (value) => { modal = value; } }),
  },
  command: {
    keys: ["\x1b[A", "\x1b[B", "\x1b[B", "\x1b[B", "\x1b[5~", "\x1b[6~", "\r", "\x7f", "\x7f", "o", "a", "é", "\x1b", "\x01", "\x1bx", "de"],
    props: () => ({ title: pick(["Choose", "T".repeat(90)]), options: some(14, (_, index) => ({ label: `${pick(["Mode", "Model", "ÉTÉ", "한글", "long ".repeat(20)])} ${index}`, value: `v${index}`, ...(chance(0.7) ? { description: pick(["", "described", "one two"]) } : {}) })) }),
    node: (props) => h(CommandPicker, { request: Object.assign(props, { onSelect: act("select") }), onClose: act("close"), onError: act("error") }),
  },
  question: {
    keys: ["\x1b[A", "\x1b[B", "\x1b[B", "\r", " ", "1", "2", "3", "9", "0x2", "\x1b", "x", "👩‍💻", "\x7f", "\x1b[D", "\x1b[C", "\t", "\x03", "\x01", "typed answer", "\x1b[200~"],
    props: () => ({ sourceId: "q", question: pick(["Pick one", "Which targets should be tested first, given the scope? ".repeat(3)]), header: pick(["Q", "Scope"]), options: Array.from({ length: 1 + int(9) }, (_, index) => ({ label: chance(0.05) ? "" : `${pick(["alpha", "beta", "long ".repeat(20)])}${index}`, description: pick(["", "described", "d ".repeat(50)]) })), multiSelect: chance(0.5), allowOther: chance(0.6) }),
    node: (question) => h(QuestionPicker, { question, onSubmit: act("answer"), onCancel: act("cancel") }),
  },
  viewport: {
    keys: ["\x1b[5~", "\x1b[5~", "\x1b[6~", "\x1b[1;5H", "\x1b[1;5F", "\x1b[H", "x"],
    props: () => ({ events: some(8, event), session: "a", all: chance(0.2) }),
    node: ({ events, session, all }, rows) => h(Box, { height: rows, flexDirection: "column" }, h(ConversationViewport, { events, sessionKey: session, expandedAll: all, modalActive: false })),
  },
};
// Paths that random keys seldom reach.
const options = (count) => Array.from({ length: count }, (_, index) => ({ label: `Entry ${index}`, value: `v${index}`, description: `about ${index}` }));
const UP = "\x1b[A"; const DOWN = "\x1b[B";
const click = (x, y) => `\x1b[<0;${x + 1};${y + 1}M`;
const drag = (x, y) => `\x1b[<32;${x + 1};${y + 1}M`;
const release = (x, y) => `\x1b[<0;${x + 1};${y + 1}m`;
const wheel = (x, y, down) => `\x1b[<${down ? 65 : 64};${x + 1};${y + 1}M`;
const SCRIPTS = [
  ["prompt", {}, ["one\ntwo\nthree", "\x01", "\x15", "\x15", "\x15", "\x19", UP, "\x1b[H", "\x0b", "\x0b", "\x0b", "\x19", "\x19", UP, UP, UP, "\x05", "\x04", "\x04", "\x1f", "\x1f"]],
  ["prompt", {}, ["alpha one", "\r", "\x1f", "alpha two", "\r", "beta", "\r", "\x12", "a", "\x12", "\x12", "\x12", "l", UP, DOWN, UP, "\x7f", DOWN, "\r", "\x12", "zz", "\r", "\x12", "x", "\x1b"]],
  ["prompt", {}, ["/", DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, wheel(5, 8, true), wheel(5, 8, false), UP, click(5, 5), "\x7f", "\x7f", "\t", "\x15", "/", UP, UP, "\t", "\x15", "/mode b", "\t", "\t", "\x15", "/mo", "\x1b", "\t", "d", "\x03", "/he", "\r"]],
  ["prompt", {}, ["first line of text\nsecond 한글 line\nthird\nfourth\nfifth\nsixth", click(6, 3), "X", click(12, 4), "Y", click(4, 2), "Z", click(3, 3), "W", click(70, 5), "V", "\x1b[1;5D", "\x1b[1;5C", "\x1bd", "\x1b[3~", "\x1b[3;5~", "\x17", "\x17"]],
  ["prompt", {}, ["a".repeat(200), "\x1b[D", UP, DOWN, "b\\", "\r", "c", "?", "\x1b\r", "\x1b[13;2u", "\n", "\x02", "\x06"]],
  ["command", { title: "Pick", options: options(12) }, ["\x1b[6~", "\x1b[6~", "\x1b[5~", DOWN, DOWN, DOWN, DOWN, DOWN, UP, UP, wheel(3, 5, true), wheel(3, 5, false), "1", "1", "\x7f", click(3, 5)]],
  ["command", { title: "Pick", options: options(12) }, ["\x1b[6~", "\x1b[6~", "\x1b[6~", click(3, 4)]],
  ["command", { title: "Pick", options: options(12) }, ["about 7", "\r"]],
  ["question", { sourceId: "q", question: "Which?", header: "H", options: options(9), multiSelect: true, allowOther: true }, [UP, " ", DOWN, " ", DOWN, " ", UP, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, click(4, 5), wheel(4, 5, true), wheel(4, 5, false), "\r"]],
  ["question", { sourceId: "q", question: "Which?", header: "H", options: options(2), multiSelect: true, allowOther: true }, [click(4, 5), click(4, 5), click(4, 4), click(4, 7)]],
  ["question", { sourceId: "q", question: "Which?", header: "H", options: options(2), multiSelect: false, allowOther: true }, ["3", "\t", "\r", "3", "ab👩c", "\x1b[D", "\x1b[D", "x", "\x7f", "\x1b[C", "\x1b[C", "\x1b[C", "\x1b", DOWN, DOWN, "\r", " a ", "\r"]],
  ["viewport", { session: "a", all: false, events: Array.from({ length: 30 }, (_, index) => ({ id: `s${index}`, type: "system", content: `line number ${index}`, timestamp: NOW })) }, [click(3, 3), drag(8, 3), release(8, 3), click(3, 3), drag(8, 6), drag(2, 5), release(2, 5), click(8, 6), drag(2, 2), drag(4, 8), release(4, 8), click(3, 3), click(3, 3), release(3, 3), "\x1b[5~", wheel(3, 3, false), wheel(3, 3, true), click(3, 23), "\x1b[5~", "\x1b[6~", "\x1b[1;5H", "\x1b[1;5F"]],
  ["viewport", { session: "a", all: false, events: [{ id: "t", type: "tool_result", toolName: "nmap", toolArgs: {}, status: "success", content: Array.from({ length: 30 }, (_, index) => `row ${index}`).join("\n"), timestamp: NOW }] }, [click(3, 2), release(3, 2), "\x1b[1;5H", click(3, 2), { session: "b" }, click(3, 2), { session: "c" }, { events: [{ id: "t", type: "system", content: "changed", timestamp: NOW }] }]],
];
const theme = extendTheme(defaultTheme, { components: { TextInput: { styles: { value: () => ({ color: PALETTE.text }) } } } });
let modal = false;
const cases = [];
crashed = false;
const randomCase = (widget) => ({ widget, columns: pick([30, 60, 80, 120]), rows: pick([10, 24, 40]), props: WIDGETS[widget].props() });
const planned = [
  ...SCRIPTS.map(([widget, props, script]) => ({ widget, columns: 80, rows: 24, props, script })),
  ...Object.keys(WIDGETS).flatMap((name) => Array(Math.ceil(count / 4)).fill(name)),
];
for (const plan of planned) {
  const { widget, script, ...initial } = typeof plan === "string" ? randomCase(plan) : plan;
  const { keys, node } = WIDGETS[widget];
  let { columns, rows, props } = initial;
  const root = mkdtempSync(join(tmpdir(), "widgets-"));
  process.env.DECEPTICON_STATE_DIR = root;
  const tree = () => h(TerminalUIProvider, { initialMode: "fullscreen" }, h(ThemeProvider, { theme }, node(props, rows)));
  actions = []; modal = false;
  const { send, stdout, app, close } = mount(columns, rows, tree()); await settle();
  const steps = [{ frame: stdout.frame }];
  const turns = script?.length ?? 6 + int(20);
  for (let turn = 0; turn < turns; turn++) {
    actions = [];
    const last = stdout.frame;
    const step = {};
    const scripted = script?.[turn];
    if (typeof scripted === "string") {
      step.key = scripted; await send(step.key);
    } else if (scripted) {
      props = { ...props, ...scripted }; step.props = props; app.rerender(tree());
    } else if (widget === "viewport" && chance(0.15)) {
      if (chance(0.6)) props = { ...props, events: [...props.events, event()] };
      else if (chance(0.5)) props = { ...props, session: `${props.session}+` };
      else props = { ...props, all: !props.all };
      step.props = props; app.rerender(tree());
    } else if (chance(0.05)) {
      columns = pick([30, 60, 80, 120]); rows = pick([10, 24, 40]);
      step.size = [columns, rows]; process.stdout.columns = columns; Object.assign(stdout, { columns, rows }); stdout.emit("resize"); app.rerender(tree());
    } else if (chance(widget === "viewport" ? 0.8 : 0.2)) {
      step.key = mouse(columns, rows); await send(step.key);
    } else { step.key = pick(keys); await send(step.key); }
    await settle();
    steps.push({ ...step, ...(stdout.frame === last ? {} : { frame: stdout.frame }), ...(actions.length ? { actions } : {}), ...(modal ? { modal } : {}) });
    if (widget !== "prompt" && actions.some(([name]) => name !== "copy")) break;
  }
  await close();
  const saved = widget === "prompt" ? JSON.parse(readFileSync(composerPath("e"), "utf8")) : undefined;
  rmSync(root, { recursive: true, force: true });
  if (crashed) console.error(`left out: ${widget} ${JSON.stringify(steps.map(({ key }) => key))}`);
  else cases.push({ widget, ...initial, steps, saved });
  crashed = false;
}
const list = (items) => `[\n${items.map((item) => JSON.stringify(item, (_, value) => (typeof value === "string" ? value.toWellFormed() : value))).join(",\n")}\n]`;
write(`{"now":${NOW},"keys":${list(keys)},"words":${list(words)},"cases":${list(cases)}}\n`, () => process.exit(0));
