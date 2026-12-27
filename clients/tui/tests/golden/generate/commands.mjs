// Runs slash commands of the original against a loopback server, a temporary
// directory and fake `docker` and `decepticon-cli` programs, and records what
// they did. Copy into clients/cli after `npm run build`, then:
// node commands.mjs <crate>/tests/fixtures/bin > commands.json
import { createServer } from "node:http";
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, existsSync, rmSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { findCommand, parseSlashCommand } from "./dist/commands/registry.js";
import { getAssistantOverride, setAssistantOverride } from "./dist/commands/assistantOverride.js";
import { getModelOverride, setModelOverride } from "./dist/commands/modelOverride.js";

const json = (body, status = 200) => ({ status, body: JSON.stringify(body) });
const bin = path.resolve(process.argv[2]);
const urls = { BLUE_SENSOR_URL: "$URL/sensor", BLUE_MONITOR_URL: "$URL/monitor", DECEPTICON_API_URL: "$URL" };
const engaged = { DECEPTICON_ENGAGEMENT: "shop", DECEPTICON_BLUE_WORKSPACE: "$ROOT/blue" };
const config = { "blue/blue.json": "{}" };
const engagementOutput = (env) => ({ FAKE_CLI_OUTPUT: JSON.stringify({ env }) });
const collector = { FAKE_COLLECTOR: "c0ffee", FAKE_MOUNTS: JSON.stringify([{ Destination: "/other" }, { Destination: "/target-logs", Type: "bind", Source: "/srv/logs" }]) };
const metrics = {
  latest_seq: 30, events_ingested_total: 31, events_evicted_total: 1, rejected_total: 0, proxy_events: 4, target_log_events: 5,
  collector_available: true, collector_start_time_seconds: 1000,
  proxy_last_received_at: "1970-01-01T00:16:41.000Z", target_log_last_received_at: "1970-01-01T00:16:42.000Z",
  collector_sources: { proxy: { records_total: 1, files_opened_total: 1 }, target_logs: { records_total: 1, files_opened_total: 1 } },
};
const watch = { watch_enabled: true, watch_backlog: 2, watch_retrying_windows: 0, watch_failures_total: 3 };
const healthy = { "GET /sensor/metrics": json(metrics), "GET /monitor/metrics": json(watch) };
const events = [
  { seq: 29, occurred_at: "2026-10-01T00:00:00Z", event_type: "http_access", method: "GET", path: "/a", status: 200 },
  { seq: 30, occurred_at: "2026-10-01T00:00:01Z", event_type: "http_access", method: "POST", path: "/b", status: 500, request_body_status: "stored" },
  { seq: 31, occurred_at: "2026-10-01T00:00:02Z", message: "login failed" },
  { seq: 32, event_type: "syslog", message: null },
];
const incidents = [
  { id: "incident-a", severity: "high", rule_id: "policy-drift", event_seq: 9, analysis_state: "pending" },
  { id: "incident\u001b[31m-b", severity: "low", rule_id: "x".repeat(90), event_seq: 10, analysis_state: "done" },
];
const sources = [{ source: "target", sensor_file: "/target-logs/a.log", events_retained: 3, last_received_at: "2026-10-01T00:00:00Z", latest_seq: 30 }];
const litellm = { LITELLM_MASTER_KEY: "fixture-master-key", DECEPTICON_LITELLM_URL: "$URL/", DECEPTICON_COMPOSE_ENV_FILE: "$ROOT/none", DECEPTICON_AUTH_CHATGPT: "true", OLLAMA_MODEL: "qwen3-coder:30b" };
const inventory = { "GET /v1/models": json({ data: [{ id: "auth/gpt-6-astra" }, { id: "ollama_chat/qwen3-coder:30b" }, { id: "openai/gpt-5.5" }, {}] }) };
const graphs = { "POST /assistants/search": json([{ graph_id: "decepticon" }, { graph_id: "soundwave" }, { graph_id: "decepticon" }]) };
const bundles = (extra) => ({ "GET /_decepticon/bundles": json({ bundles: [{ name: "standard", enabled: true, graphs: ["decepticon", "soundwave"] }, { name: "plugins", enabled: false, graphs: [] }], ...extra }),
  "POST /_decepticon/bundles/plugins/enable": json({ bundle: "plugins", enabled: true, graphs: ["vulnresearch"], skipped: ["other"] }),
  "POST /_decepticon/bundles/standard/disable": json({ bundle: "standard", enabled: false, graphs: ["decepticon"], skipped: [] }),
  "POST /_decepticon/bundles/a%20b/enable": json({ detail: "Unknown bundle" }, 404) });

const scenarios = [
  { name: "simple commands", steps: ["/tui", "/tui inline", "/mouse off", "/answer", "/clear", "/new", "/new keep", "/quit", "/exit", "/resume", "/resume thread-id", "/r", "/shortcuts", "/plan", "/plan keep", "/help", "/?"] },
  { name: "local commands", steps: ["/status", "/doctor", "/sessions all", "/queue clear", "/alerts incident-a", "/export markdown a.md"] },
  { name: "file", files: { "a.md": "  hello é😀 \n", "empty.txt": " \n" }, steps: ["/file", "/file $ROOT/a.md", "/f $ROOT/empty.txt", "/file $ROOT/missing", "/file ~/a.md", "/file $ROOT"] },
  { name: "mode", steps: ["/mode", { pick: "red" }, "/mode intake", "/mode plan", "/mode PLAN", "/mode", "/mode other", "/mode blue 127.0.0.1:3000"] },
  { name: "mode without a picker", noPicker: true, env: { DECEPTICON_ASSISTANT_ID: "soundwave" }, steps: ["/mode"] },
  { name: "mode refused by the screen", refuse: true, steps: ["/mode red", "/mode plan"] },
  { name: "mode blue without a sensor", steps: ["/mode blue", "/mode BLUE"] },
  { name: "mode blue with a running sensor", routes: healthy, steps: ["/mode blue"] },
  { name: "mode blue starts the sensor", env: { ...engaged, ...engagementOutput({ BLUE_TARGET_UPSTREAM: "http://127.0.0.1:3000", BLUE_TARGET_ID: "web" }) }, files: config, steps: ["/mode blue"] },
  { name: "mode blue start failure", env: { ...engaged, ...engagementOutput({ BLUE_TARGET_UPSTREAM: "http://127.0.0.1:3000" }), FAKE_DOCKER_ERROR: "no daemon" }, files: config, steps: ["/mode blue"] },
  { name: "agent", env: { DECEPTICON_ASSISTANT_ID: "launcher" }, routes: graphs, steps: ["/agent", "/agent soundwave", "/agent", "/agent missing", "/agent clear", "/agent off"] },
  { name: "agent errors", routes: { "POST /assistants/search": { status: 503, body: "catalog unavailable" } }, steps: ["/agent", "/agent soundwave"] },
  { name: "agent refused by the screen", refuse: true, routes: graphs, steps: ["/agent soundwave", "/agent clear"] },
  { name: "plugins", routes: bundles({ toggle_supported: true }), steps: ["/plugins", "/plugins enable plugins", "/plugins disable standard", "/plugins enable a b", "/plugins enable nope", "/plugins enable", "/plugins other", "/plugins list"] },
  { name: "plugins without toggles", routes: bundles({ toggle_supported: false }), steps: ["/plugins", "/plugins enable plugins", "/plugins disable plugins"] },
  { name: "plugins unavailable", steps: ["/plugins", "/plugins enable plugins"] },
  { name: "model", env: litellm, routes: inventory, steps: ["/model", { pick: "auth/gpt-6-astra" }, "/model", "/model ollama_chat/qwen3-coder:30b", "/model auth/gpt-6.1-sol", "/model openai/gpt-5.5", "/model clear", "/model off"] },
  { name: "model without a picker", noPicker: true, env: litellm, routes: inventory, steps: ["/model", "/model auth/gpt-6-astra", "/model"] },
  { name: "model without registered routes", noPicker: true, env: litellm, routes: { "GET /v1/models": json({ data: [] }) }, steps: ["/model"] },
  { name: "model lookup failures", env: litellm, routes: { "GET /v1/models": json({ models: [] }) }, steps: ["/model", "/model auth/gpt-6-astra"] },
  { name: "model lookup HTTP failure", env: litellm, steps: ["/model auth/gpt-6-astra"] },
  { name: "model lookup network failure", env: { ...litellm, DECEPTICON_LITELLM_URL: "http://127.0.0.1:1" }, steps: ["/model"] },
  { name: "scope", env: { DECEPTICON_ENGAGEMENT: "direct", DECEPTICON_WORKSPACE_PATH: "$ROOT" }, files: { "candidate.json": "{}" }, steps: ["/scope", "/scope import candidate.json", "/scope import missing.json --confirm", "/scope import candidate.json --confirm", "/scope import . --confirm"] },
  { name: "scope outside an engagement", steps: ["/scope import candidate.json --confirm"] },
  { name: "blue usage", steps: ["/blue", "/blue nope", "/blue up", "/blue up example.com:80", "/blue engagement", "/blue engagement list", "/blue inbox a", "/blue bookmark incident-a", "/blue bookmarks"] },
  { name: "blue up", steps: ["/blue up 127.0.0.1:3000", "/blue up localhost:3000 --logs \"/srv/my logs\""] },
  { name: "blue up with settings", env: { DECEPTICON_COMPOSE_PROJECT: "custom", DECEPTICON_COMPOSE_ENV_FILE: "/x/.env", BLUE_HOST_GATEWAY_IP: "10.0.0.1", BLUE_SENSOR_COMPOSE_FILE: "/a.yaml", BLUE_SENSOR_LOGS_COMPOSE_FILE: "/b.yaml" }, steps: ["/blue up 127.0.0.1:3000 --logs=/srv/logs"] },
  { name: "blue up without a gateway", env: { FAKE_GATEWAY: "unknown" }, steps: ["/blue up 127.0.0.1:3000"] },
  { name: "blue up from the engagement", env: { ...engaged, ...engagementOutput({ BLUE_TARGET_UPSTREAM: "http://127.0.0.1:3000", BLUE_TARGET_LOG_DIR: "/srv/logs", BLUE_TARGET_ID: "web", BLUE_EXTRA: "1" }) }, files: config, steps: ["/blue up", "/blue up localhost:4000 --logs /other", "/blue stop"] },
  { name: "blue up with an unusable engagement", env: { ...engaged, ...engagementOutput({}) }, files: config, steps: ["/blue up"] },
  { name: "blue up with invalid engagement output", env: { ...engaged, FAKE_CLI_OUTPUT: "not json" }, files: config, steps: ["/blue up"] },
  { name: "blue up without an environment mapping", env: { ...engaged, FAKE_CLI_OUTPUT: "{}" }, files: config, steps: ["/blue up"] },
  { name: "blue engagement", env: { FAKE_CLI_OUTPUT: " {\"version\": 1}\n" }, steps: ["/blue engagement create --label shop --target 127.0.0.1:3000", "/blue engagement create --confirm --label shop"] },
  { name: "blue engagement failure", env: { FAKE_CLI_ERROR: "label is invalid" }, steps: ["/blue engagement create"] },
  { name: "blue engagement silent failure", env: { FAKE_CLI_ERROR: "silent" }, steps: ["/blue engagement create"] },
  { name: "blue engagement without the program", env: { DECEPTICON_CLI_BIN: "missing-cli" }, steps: ["/blue engagement create"] },
  { name: "blue status", env: { ...collector, FAKE_PS: "NAME STATUS\nblue running\n" }, routes: healthy, steps: ["/blue status", "/blue verify", "/blue metrics"] },
  { name: "blue status proxy only", env: { FAKE_COLLECTOR: "c0ffee", FAKE_MOUNTS: "[]" }, routes: { "GET /sensor/metrics": json({ latest_seq: 1 }), "GET /monitor/metrics": json({}) }, steps: ["/blue status", "/blue verify"] },
  { name: "blue status without services", steps: ["/blue status", "/blue verify", "/blue metrics", "/blue sources", "/blue incidents", "/blue events", "/blue analyze", "/blue stop", "/blue down"] },
  { name: "blue docker failure", env: { FAKE_DOCKER_ERROR: "no daemon" }, steps: ["/blue status", "/blue stop"] },
  { name: "blue queries", routes: { ...healthy, "GET /sensor/events?after=10&limit=20": json({ events }), "GET /sensor/events?after=0&limit=100": json({ events: [] }),
    "GET /sensor/sources?limit=20": json({ sources, has_more: true }), "GET /sensor/sources?limit=1": json({ sources: [], has_more: false }),
    "GET /monitor/incidents?limit=20": json({ incidents }), "GET /monitor/incidents?limit=1": json({ incidents }), "GET /monitor/incidents?limit=2": json({ incidents: [] }) },
    steps: ["/blue events", "/blue events 100", "/blue events 0", "/blue events x", "/blue sources", "/blue sources 1", "/blue sources 101", "/blue incidents", "/blue incidents 1", "/blue incidents 2", "/blue incidents 1.5", "/blue analyze"] },
  { name: "blue never follows redirects", routes: { "GET /sensor/metrics": { status: 302, body: "", location: "/sensor/elsewhere" }, "GET /sensor/elsewhere": json(metrics) }, steps: ["/blue events"] },
  { name: "blue rejects a malformed page", routes: { ...healthy, "GET /sensor/sources?limit=20": json({}) }, steps: ["/blue sources"] },
  { name: "blue analyze refused by the screen", refuse: true, routes: healthy, steps: ["/blue analyze"] },
];

async function run(scenario) {
  const root = mkdtempSync(path.join(tmpdir(), "commands-golden-"));
  for (const [name, text] of Object.entries(scenario.files ?? {})) {
    mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
    writeFileSync(path.join(root, name), text);
  }
  const requests = [];
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    requests.push(`${request.method} ${request.url}${body ? ` ${body}` : ""}`);
    const reply = scenario.routes?.[`${request.method} ${request.url}`] ?? json({}, 404);
    response.writeHead(reply.status, { "content-type": "application/json", ...(reply.location ? { location: reply.location } : {}) }).end(reply.body);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${server.address().port}`;
  const hide = (text) => text.replaceAll(root, "$ROOT").replaceAll(url, "$URL");
  const fill = (text) => text.replaceAll("$ROOT", root).replaceAll("$URL", url);
  const log = path.join(root, "programs.log");
  const saved = { ...process.env };
  for (const name of Object.keys(process.env)) delete process.env[name];
  Object.assign(process.env, { PATH: `${bin}:/usr/bin:/bin`, HOME: root, FAKE_LOG: log });
  for (const [name, value] of Object.entries({ ...urls, ...scenario.env })) process.env[name] = fill(value);
  const calls = [];
  let picker;
  const call = (kind, ...values) => { calls.push([kind, ...values.map((value) => hide(value))]); };
  const context = {
    addSystemEvent: (text) => call("event", text),
    clearEvents: () => call("clear"),
    submit: (text) => call("submit", text),
    exit: () => call("exit"),
    resume: () => call("resume"),
    ...(scenario.noPicker ? {} : { openPicker: (request) => { picker = request; calls.push(["picker", request.title, request.options.map(({ label, value, description }) => [label, value, description ?? null])]); } }),
    runLocalCommand: (name, args) => call("local", name, args),
    selectAssistant: (name) => { call("assistant", name); return !scenario.refuse; },
    mutateWorkspace: async (commit) => { await commit(); return true; },
    restoreSession: (id) => call("restore", id),
    terminalCommand: (name, value) => call("terminal", name, value),
  };
  for (const step of scenario.steps) {
    calls.push(["step", step.pick ?? step]);
    if (step.pick) await picker.onSelect(step.pick);
    else {
      const { name, args } = parseSlashCommand(fill(step));
      await findCommand(name).execute(args, context);
      // Some commands do not return their promise.
      await new Promise((resolve) => setTimeout(resolve, 150));
    }
  }
  const programs = existsSync(log) ? hide(readFileSync(log, "utf8")).split("\n").slice(0, -1) : [];
  const result = { calls, requests, programs, assistant: getAssistantOverride(), model: getModelOverride() };
  setAssistantOverride("");
  setModelOverride("");
  for (const name of Object.keys(process.env)) delete process.env[name];
  Object.assign(process.env, saved);
  server.closeAllConnections();
  server.close();
  rmSync(root, { recursive: true, force: true });
  return { ...scenario, env: { ...urls, ...scenario.env }, result };
}

const results = [];
for (const scenario of scenarios) results.push(await run(scenario));
process.stdout.write(`${JSON.stringify(results, null, 1)}\n`);
