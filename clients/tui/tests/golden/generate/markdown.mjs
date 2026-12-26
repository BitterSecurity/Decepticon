// Records renderMarkdown of the Ink client.
// Copy into clients/cli of an installed checkout that has dist/, then:
//   node markdown.mjs [random documents=150] [seed=5] > markdown.json
import { execFileSync } from "node:child_process";
import { text as readText } from "node:stream/consumers";

const MODES = {
  plain: { FORCE_COLOR: "0", FORCE_HYPERLINK: "0" },
  color: { FORCE_COLOR: "3", FORCE_HYPERLINK: "0" },
  link: { FORCE_COLOR: "3", FORCE_HYPERLINK: "1" },
  tmux: { FORCE_COLOR: "3", FORCE_HYPERLINK: "1", TMUX: "/tmp/tmux" },
};

const FIXED = [
  "", " ", "plain text", "# Title\n\nSome **bold**, *italic*, ~~gone~~ and `code:x:`.",
  "Setext\n===\n\nSecond\n---\n\ntext", "- one\n- two\n  - nested\n  - more\n    1. deep\n- three",
  "1. one\n2. two\n\n   para\n3. three", "3) a\n4) b\n- c\n+ d\n* e", "- [ ] open\n- [x] done\n- plain",
  "- [ ] open\n\n- [x] done\n\n  more", "- [x] **bold**\n\n- - [ ] a\n\n    b", "> quote\n> more\nlazy\n\n> > nested\n> - list\nlazy",
  "```js\nconst a = 1;\n\nlet b;\n```\nafter", "~~~\nx\n~~~", "```\nunclosed", "    indented\n\n    code\ntext", "  ```\n  a\n   b\n  ```",
  "| a | b |\n|---|:-:|\n| 1 | **2** |\n| x \\| y | `c:d` |\n| short |\n| a | b | c |", "a|b\n-|-\n![i](u)|x\nz|![j](v \"t\")",
  "|![h](x)|b|\n|-|-|\n|1|2|", "|b|![h](x)|\n|-|-|\n|1|2|\n|![a](b)|2|", "| 漢字 | 👩‍👩‍👧 |\n|---|---|\n| é | :smile: |",
  "[text](http://a.b/c+d) and <http://x.y> and www.site.com, me@x.org.", "[ref][A b] and [a  b] and [missing]\n\n[a b]: <http://r> 'Title'",
  "![alt](img.png \"T\") after", "line  \nbreak\\\nagain", "*a  \nb*", "a <br /> b &amp; &lt;x&gt; &quot;q&quot; &#39;", "---\n***\n___",
  "<div>\nhtml\n</div>\n\nafter <b>x</b> <a href=\"x\">http://no.link</a> http://yes.link",
  "Run :rocket: `:rocket:` :nope: 10:30:45", "word ".repeat(60), "x".repeat(300), "**" + "bold words ".repeat(20) + "**",
  "a\r\nb\rc", "***both*** __u__ _i_ a_b_c **a*b*c** *a**b**c*", "\\*esc\\* \\# \\`", "[a](<b c> 'd') [e](f(g)h) [i](j", "* a\n\n\n* b\n\n    code\n* c",
  "- a\n    - b\n        - c\n            - d\n                - e", "1. a\n   - b\n   - c\n2. d", "Term\n: def\n\n[^1]: note", "-     code\nlazy", "  > a\n   > b\n    > c", "*a *b c* d* **e *f **g** h* i**", "a *b \\\nc \\\nd* e", "- [x]\n\n- [ ] ", "- [x] - a\n\n  b",
  "#no\n#\n## x ##\n####### seven",
];
const PIECES = [
  "word", "two words", " ", "  ", "\n", "\n", "\n\n", "\n  ", "\n    ", "\t", "*", "**", "_", "__", "~~", "~", "`", "``", "```", "\n```\n", "\n- ", "\n* ", "\n1. ",
  "\n2) ", "\n  - ", "\n   ", "\n> ", "> ", "\n# ", "#", "\n---\n", "\n===\n", "[", "]", "(", ")", "[x](y)", "![x](y)", "[ ] ", "[x] ", "<", ">", "<br />", "<b>", "</b>",
  "<a href='q'>", "</a>", "<!-- c -->", "\n<div>\n", "\n</div>\n\n", "http://ex.com/a+b", "www.ex.com", "a@b.co", ":smile:", ":", ".", ",", "!", "|", "\n|a|b|\n|-|-|\n|c|d|\n",
  "\n|a|\n|-|\n", "\\", "\\*", "&amp;", "&lt;", "é", "漢字", "👍", "👩‍💻", "  \n", "\\\n", "\n[r]: http://t 'u'\n", "[r]", "[t][r]", "\"", "'", "\n\n    code\n", "a_b_c", "**b**", "*i*",
  "averyveryverylongwordthatdoesnotfitinanarrowterminal", "0", "9.", "-", "+", "\u00a0", "\n\n\n",
];

function random(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
    return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
  };
}

function documents(count, seed) {
  const next = random(seed);
  const texts = FIXED.map((text) => ({ text, columns: 80 }));
  for (let index = 0; index < count; index++) {
    const length = 1 + Math.floor(next() * 24);
    const pieces = Array.from({ length }, () => PIECES[Math.floor(next() * PIECES.length)]);
    texts.push({ text: pieces.join(""), columns: [24, 40, 80][Math.floor(next() * 3)] });
  }
  return texts;
}

if (process.env.MARKDOWN_MODE) {
  const { renderMarkdown } = await import("./dist/utils/markdown.js");
  const output = JSON.parse(await readText(process.stdin)).map(({ text, columns }) => {
    process.stdout.columns = columns;
    // A cut surrogate pair prints as two replacement characters.
    return renderMarkdown(text).toWellFormed();
  });
  process.stdout.write(JSON.stringify(output));
} else {
  const cases = documents(Number(process.argv[2] ?? 150), Number(process.argv[3] ?? 5));
  const { FORCE_COLOR, NO_COLOR, TMUX, TERM, ...env } = process.env;
  for (const [mode, settings] of Object.entries(MODES)) {
    const output = JSON.parse(execFileSync(process.execPath, [import.meta.filename], {
      input: JSON.stringify(cases),
      env: { ...env, ...settings, TERM: "xterm", MARKDOWN_MODE: mode },
      maxBuffer: 1 << 30,
      stdio: ["pipe", "pipe", "ignore"],
    }));
    cases.forEach((entry, index) => { entry[mode] = output[index]; });
  }
  process.stdout.write(`[\n${cases.map((entry) => JSON.stringify(entry)).join(",\n")}\n]\n`);
}
