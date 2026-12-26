// Random element trees rendered by Ink. Copy into clients/cli of an installed
// checkout, then: node ink_trees.mjs [count] [seed] > ink_trees.json
import React from "react";
import chalk from "chalk";
import { Box, Text, renderToString } from "ink";

const count = Number(process.argv[2] ?? 120);
let seed = Number(process.argv[3] ?? 7);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const words = [
  "a", "scan", "the target", "192.168.0.1", "  indented", "trailing ", "한글 입력", "日本語テキスト", "✔ done", "⚠", "⚠️ risk", "✓",
  "👩‍💻 dev", "🇺🇸", "1️⃣", "e\u0301clair", "e\u0301", "averyveryverylongtokenthatneedstobreak", "x\ny", "line one\n\nline three", "\t tab", "…",
  "\x1b[31mred\x1b[39m plain", "\x1b[1mbold \x1b[2mdim\x1b[22m", "\x1b[38;5;200mpink words here\x1b[0m", "\x1b]8;;http://a.b/c\x07a link with words\x1b]8;;\x07",
  "\x1b[2Jcleared", "\x1b[1;4;32mmany\x1b[0m", "각각", "ﾊﾟ", "❤️", "❤", "", " ", "r\r\nn", "\x1b[3", "\u200b", "🏽", "☝🏽",
];
const colors = ["#101010", "#ff8800", "#d4d4d4", "#66ccff"];
const content = () => Array.from({ length: 1 + int(3) }, () => pick(words)).join(pick([" ", "", " · "]));
const textNode = (depth) => {
  const style = {};
  if (chance(0.5)) style.color = pick(colors);
  if (chance(0.15)) style.backgroundColor = pick(colors);
  for (const name of ["dimColor", "bold", "italic", "underline", "strikethrough", "inverse"]) if (chance(0.12)) style[name] = true;
  if (chance(0.3)) style.wrap = "truncate-end";
  const children = Array.from({ length: 1 + int(3) }, () => (depth > 0 && chance(0.35) ? textNode(depth - 1) : content()));
  return { type: "text", style, children };
};
const boxNode = (depth) => {
  const style = {};
  if (chance(0.55)) style.flexDirection = "column";
  // The client only wraps rows.
  else if (chance(0.3)) style.flexWrap = "wrap";
  if (chance(0.25)) style.flexGrow = 1 + int(2);
  if (chance(0.2)) style.flexShrink = 0;
  if (chance(0.1)) style.flexBasis = 0;
  if (chance(0.15)) style.columnGap = 1 + int(2);
  if (chance(0.12)) style.width = 1 + int(30);
  if (chance(0.12)) style.height = 1 + int(5);
  if (chance(0.1)) style.minHeight = 1 + int(4);
  for (const name of ["marginTop", "marginBottom", "marginLeft", "marginRight", "paddingX"]) if (chance(0.15)) style[name] = 1 + int(2);
  if (chance(0.2)) style.backgroundColor = pick(colors);
  if (chance(0.2)) {
    style.borderColor = pick(colors);
    style.borderStyle = pick(["round", "single"]);
    if (style.borderStyle === "single") style.borderBottom = style.borderLeft = style.borderRight = false;
  }
  if (chance(0.2)) style.overflowY = "hidden";
  const children = Array.from({ length: int(5) }, () => (depth > 0 && chance(0.5) ? boxNode(depth - 1) : textNode(2)));
  return { type: "box", style, children };
};
const element = (node, key) =>
  typeof node === "string" ? node : React.createElement(node.type === "box" ? Box : Text, { ...node.style, key }, ...node.children.map(element));

const cases = [];
while (cases.length < count) {
  const tree = boxNode(2);
  const columns = pick([6, 13, 24, 40, 80]);
  chalk.level = pick([0, 1, 2, 3, 3]);
  cases.push({ columns, level: chalk.level, tree, output: renderToString(element(tree), { columns }) });
}
process.stdout.write(`[\n${cases.map((item) => JSON.stringify(item)).join(",\n")}\n]\n`);
