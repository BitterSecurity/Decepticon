// Records which terminals the Ink client's libraries give colors and links.
// Copy into clients/cli of an installed checkout that has dist/, then:
//   node terminal_options.mjs > terminal_options.json
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const ENVIRONMENTS = [
  {}, { TERM: "xterm" }, { TERM: "xterm-256color" }, { TERM: "dumb" }, { TERM: "dumb", COLORTERM: "truecolor" }, { TERM: "xterm", NO_COLOR: "1" },
  { TERM: "xterm", NODE_DISABLE_COLORS: "" }, { TERM: "vt220" }, { TERM: "con80x25" }, { TERM: "conx25" }, { TERM: "st" }, { TERM: "foot" }, { TERM: "foot-direct" },
  { TERM: "foot", COLORTERM: "1" }, { TERM: "foot", COLORTERM: "" }, { TERM: "LINUX" }, { TERM: "xterm-kitty" }, { TERM: "xterm-ghostty" }, { TERM: "alacritty" },
  { TERM: "alacritty", COLORTERM: "truecolor" }, { TERM: "tmux-256color", TMUX: "x" }, { TERM: "screen" }, { TERM: "foot", TMUX: "" }, { TERM: "foot", TMUX: "x" },
  { TERM: "xterm", TERM_PROGRAM: "iTerm.app", TERM_PROGRAM_VERSION: "3.1.0" }, { TERM: "xterm", TERM_PROGRAM: "iTerm.app", TERM_PROGRAM_VERSION: "3.0.9" },
  { TERM: "xterm", TERM_PROGRAM: "iTerm.app", TERM_PROGRAM_VERSION: "2.9" }, { TERM: "xterm", TERM_PROGRAM: "iTerm.app" }, { TERM: "foot", TERM_PROGRAM: "Apple_Terminal" },
  { TERM: "foot", TERM_PROGRAM: "Hyper" }, { TERM: "foot", TERM_PROGRAM: "HyperTerm" }, { TERM: "xterm", TERM_PROGRAM: "vscode", TERM_PROGRAM_VERSION: "1.72.0" },
  { TERM: "xterm", TERM_PROGRAM: "vscode", TERM_PROGRAM_VERSION: "1.71.9" }, { TERM: "xterm", TERM_PROGRAM: "vscode", TERM_PROGRAM_VERSION: "2.0" },
  { TERM: "xterm", TERM_PROGRAM: "WezTerm", TERM_PROGRAM_VERSION: "20230712-072601" }, { TERM: "xterm", TERM_PROGRAM: "WezTerm", TERM_PROGRAM_VERSION: "20200619" },
  { TERM: "xterm", TERM_PROGRAM: "ghostty" }, { TERM: "xterm", VTE_VERSION: "5000" }, { TERM: "xterm", VTE_VERSION: "0.50.0" }, { TERM: "xterm", VTE_VERSION: "0.50.1" },
  { TERM: "xterm", VTE_VERSION: "4601" }, { TERM: "xterm", VTE_VERSION: "0.49" }, { TERM: "xterm", VTE_VERSION: "1.0" }, { TERM: "xterm", WT_SESSION: "" },
  { TERM: "xterm", WT_SESSION: "x", CI: "1", GITHUB_ACTIONS: "1" }, { TERM: "xterm", CI: "1" }, { TERM: "xterm", CI: "1", TRAVIS: "1" }, { TERM: "xterm", CI: "", CI_NAME: "codeship" },
  { TERM: "xterm", CI: "1", DRONE: "1" }, { TERM: "xterm", CI: "1", GITEA_ACTIONS: "1" }, { TERM: "xterm", TEAMCITY_VERSION: "9.1.0" }, { TERM: "xterm", TEAMCITY_VERSION: "9.0.5" },
  { TERM: "xterm", TEAMCITY_VERSION: "10.1" }, { TERM: "foot", TF_BUILD: "1", AGENT_NAME: "a" }, { TERM: "xterm", FORCE_COLOR: "0" }, { TERM: "xterm", FORCE_COLOR: "" },
  { TERM: "foot", FORCE_COLOR: "1" }, { TERM: "foot", FORCE_COLOR: "2" }, { TERM: "foot", FORCE_COLOR: "3" }, { TERM: "foot", FORCE_COLOR: "9" }, { TERM: "xterm", FORCE_COLOR: "true" },
  { TERM: "xterm", FORCE_COLOR: "false" }, { TERM: "xterm", FORCE_COLOR: "x" }, { TERM: "xterm", FORCE_HYPERLINK: "1" }, { TERM: "xterm", FORCE_HYPERLINK: "0" },
  { TERM: "xterm", FORCE_HYPERLINK: "00x" }, { TERM: "xterm", FORCE_HYPERLINK: "" }, { TERM: "xterm", FORCE_HYPERLINK: "yes" }, { TERM: "xterm", NETLIFY: "1" },
];
const ARGUMENTS = [["--no-color"], ["--color"], ["--color=never"], ["--color=always"], ["--color=256"], ["--color=16m"], ["--no-hyperlink"], ["--hyperlink=always"], ["--", "--no-color"]];

if (process.env.OPTIONS_OUTPUT) {
  const { renderMarkdown } = await import("./dist/utils/markdown.js");
  const { default: chalk } = await import("chalk");
  const code = "\u001b[";
  writeFileSync(process.env.OPTIONS_OUTPUT, JSON.stringify({
    level: chalk.level,
    styles: renderMarkdown("*x*").includes(code),
    headings: renderMarkdown("# x").includes(code),
    tables: renderMarkdown("|a|\n|-|\n|b|").includes(`${code}90m`),
    links: renderMarkdown("[a](b)").includes("]8;;"),
    tmux: process.env.TERM?.startsWith("screen") || process.env.TERM?.startsWith("tmux") || process.env.TMUX !== undefined,
  }));
} else {
  const directory = mkdtempSync(join(tmpdir(), "options-"));
  const output = join(directory, "output");
  const base = { PATH: process.env.PATH, HOME: directory, SHELL: "/bin/sh", OPTIONS_OUTPUT: output };
  const cases = [
    ...ENVIRONMENTS.flatMap((env) => [true, false].map((terminal) => ({ env, args: [], terminal }))),
    ...ARGUMENTS.flatMap((args) => [true, false].map((terminal) => ({ env: { TERM: "xterm", TERM_PROGRAM: "ghostty" }, args, terminal }))),
  ];
  for (const entry of cases) {
    // An unset TERM stays unset: script(1) would not add one.
    const env = { ...base, ...entry.env };
    const command = [process.execPath, import.meta.filename, ...entry.args];
    if (entry.terminal) execFileSync("script", ["-qec", command.join(" "), "/dev/null"], { env, stdio: ["ignore", "pipe", "ignore"] });
    else execFileSync(command[0], command.slice(1), { env, stdio: ["ignore", "pipe", "ignore"] });
    entry.expected = JSON.parse(readFileSync(output, "utf8"));
  }
  rmSync(directory, { recursive: true });
  process.stdout.write(`[\n${cases.map((entry) => JSON.stringify(entry)).join(",\n")}\n]\n`);
}
