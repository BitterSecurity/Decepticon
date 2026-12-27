// Requests and documents for comparing the two gateways. All of them are made up.

const ID = "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1";
const CLIENT = { decepticon_version: "1.1.13", os: "linux" };

/** A small repeatable random number generator (mulberry32). */
function random(seed: number) {
  let state = seed >>> 0;
  const next = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let mixed = Math.imul(state ^ (state >>> 15), state | 1);
    mixed ^= mixed + Math.imul(mixed ^ (mixed >>> 7), mixed | 61);
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  };
  const pick = <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)];
  return { next, pick };
}

const SLUGS = ["nmap", "recon", "x", "a.b-c_1", "A9", "a".repeat(64), "a".repeat(65), "", "-a", "a b", "a\n", "\u212a", "\u017f", "1.2.3", "10.0.0.5", "x86_64", "evil.example.com", "🙂"];
const NUMBERS = [0, 1, -1, 1.5, 1718880000, 1718880000.1239, 0.0005, 1e-7, 123456789012345680000, 1e21, 1.5e300, 253402300800, 8640000000000, 8640000000001, 9007199254740992, -0.5, 0.1 + 0.2, 5e-324];
const PARTS = [
  "scan ", "10.0.0.5", "1.10.10.0.95.7", "ESXI10.10.0.95", "255.255.255.256", "fe80::1ff:fe23:4567:890a", "21:35:00", "::1", "a::", "00:1b:44:11:3a:b7", "target.example.com", "json.load(", "os.uname().nodename", "app.corp.internal", "https://", "HTTP://x", "admin@corp.internal", "a@b.c", "admin:hunter2@db", "bolt://neo4j:7687",
  "AKIAIOSFODNN7EXAMPLE", "eyJhbGciOi.eyJzdWIiOiI.SflKxwRJSMeKKF2QT4", "-----BEGIN RSA PRIVATE KEY-----", "wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEYabcd1234", "abc/+==", "<HOST_1>", "<DOMAIN_1>", " ", "\n", "\t", ".", ":", "@", "(", "é", "\u0085", "\ufeff", "\u2028", "\u00a0", "\u212a.com", "\u017fite.org", "🙂", "\ud800", "\udc00", "\u0000", "\u007f", "\"", "\\", "1.2", "v1.1.13", "_", "-", "%", "x",
];
const CODES = ["T1046", "T1046.001", "T104", "TA0001", "TA00011", "CWE-89", "CWE-123456", "CVE-2021-44228", "CVE-2021-1", "T1046\n", 5, null];

type Random = ReturnType<typeof random>;

function text({ next, pick }: Random): string {
  if (next() < 0.03) return pick(["x", "🙂", "e\u0301", "\ud800"]).repeat(pick([64, 8000, 8001, 16000, 16001]));
  // Most texts are clean, so that whole batches often are.
  if (next() < 0.7) return pick(["try UNION-based SQLi on <HOST_1>", "the login looks injectable", "\ud83d ok \u2028 é", ""]);
  return Array.from({ length: Math.floor(next() * 6) }, () => pick(PARTS)).join("");
}

function field(name: string, source: Random): unknown {
  const { next, pick } = source;
  if (next() < 0.02) return pick([null, true, 5, "x", [], {}, "y".repeat(40), Array(70).fill("T1190"), { length: 100 }, { length: 0 }, { length: null }, { a: [1, { b: "10.0.0.5" }] }]);
  const good = next() < 0.93;
  if (/^(ts|duration_ms|tokens|cost_usd|count|step)$/.test(name)) return good ? pick([0, 1, 7, 1718880000]) : pick(NUMBERS);
  if (/^(text|observation|args_text|session_id)$/.test(name)) return text(source);
  if (/^(cwe|cve|mitre_)/.test(name)) {
    const valid = { cwe: "CWE-89", cve: "CVE-2021-44228", mitre_tactics: "TA0001", mitre_techniques: "T1190" }[name];
    return Array.from({ length: next() < 0.05 ? pick([16, 17, 32, 33]) : Math.floor(next() * 3) }, () => (good ? valid : pick(CODES)));
  }
  const choices: Record<string, string[]> = {
    type: ["tool.call", "trajectory.step", "telemetry.drop", "llm.call"],
    status: ["ok", "error"],
    source: ["event", "trajectory"],
    event_type: ["tool.call", "agent.turn"],
    output_bucket: ["0-128", "10k+"],
    msgs_bucket: ["1-5", "50+"],
    role: ["human", "agent", "tool"],
    model: ["claude-opus-4-8", "qwen3-coder:30b", "claude-sonnet-4-5@20250929"],
  };
  if (good) return pick(choices[name] ?? ["recon", "nmap", "high", "x-1"]);
  if (name === "model") return pick(["a:b:c", "qwen:", "a".repeat(128), "a".repeat(129), "qwen@alice.example.com", ...SLUGS]);
  return pick(SLUGS);
}

const FIELDS = "agent tool status model category attack_phase duration_ms tokens cost_usd count source event_type output_bucket msgs_bucket prompt_len_bucket severity confidence detected phase status_objective role step session_id text observation args_text mitre_tactics mitre_techniques cwe cve".split(" ");

function event(source: Random): unknown {
  const { next, pick } = source;
  if (next() < 0.01) return pick([null, 1, "x", []]);
  const names = [...(next() < 0.99 ? ["type"] : []), ...(next() < 0.99 ? ["ts"] : [])];
  for (let left = Math.floor(next() * 6); left > 0; left--) names.push(pick(FIELDS));
  if (next() < 0.02) names.push(pick(["command", "__proto__", "10", "constructor", "Type"]));
  names.sort(() => next() - 0.5);
  return Object.fromEntries(names.map((name) => [name, field(name, source)]));
}

/** Changes that make a body something else than what `JSON.stringify` writes. */
function damage(body: string, { next, pick }: Random): string {
  const at = Math.floor(next() * body.length);
  const parts = ["", " ", "\n", "\u00a0", ",", "}", "]", '"', "\\u12", "\\x", "0", "01", "1.", "-", "1e400", "-1e400", "1E+2", "tru", "NaN", "\u0001", '"type":5,', "[".repeat(5000)];
  return body.slice(0, at) + pick(parts) + body.slice(at + Math.floor(next() * 3));
}

export function document(seed: number): string {
  const source = random(seed);
  const { next, pick } = source;
  const rare = <T>(usual: T, others: readonly unknown[]): unknown => (next() < 0.015 ? pick(others) : usual);
  const client = {
    decepticon_version: rare(CLIENT.decepticon_version, ["", " ", "1".repeat(33), 5, null]),
    os: rare(pick(["linux", "darwin", "windows"]), ["bsd", null]),
    ...(next() < 0.5 ? { arch: rare("x86_64", SLUGS) } : {}),
    ...(next() < 0.5 ? { py: rare("3.13", ["3", "3.13.1", "3.13.1.2", "3.13\n", "3".repeat(17), 3.13]) } : {}),
    ...(next() < 0.01 ? { host: "x" } : {}),
  };
  const batch: Record<string, unknown> = {
    schema_version: rare("1.0", ["1.1", 1, null]),
    tier: rare(pick(["A", "R"]), ["B", null]),
    install_id: rare(ID, [ID.toUpperCase(), ID + "\n", ID.slice(1), "11111111-1111-1111-1111-111111111111", 5]),
    client: rare(client, [null, [], "x"]),
    events: rare(Array.from({ length: 1 + Math.floor(next() * 4) }, () => event(source)), [[], {}, null, Array(501).fill({ type: "tool.call", ts: 1 }), Array(500).fill({ type: "tool.call", ts: 1 })]),
  };
  if (next() < 0.01) batch.extra = "10.0.0.5";
  if (next() < 0.01) delete batch[pick(Object.keys(batch))];
  const body = JSON.stringify(batch, null, pick([0, 0, 1]));
  return next() < 0.08 ? damage(body, source) : body;
}

interface Case {
  name: string;
  url?: string;
  init: RequestInit;
  env?: Record<string, unknown>;
}

const BATCH = { schema_version: "1.0", tier: "A", install_id: ID, client: CLIENT, events: [{ type: "tool.call", ts: 1 }] };

function post(body: BodyInit, headers: Record<string, string> = {}): RequestInit {
  return { method: "POST", headers: { "content-type": "application/json", ...headers }, body };
}

export function requests(): Case[] {
  const valid = JSON.stringify(BATCH);
  const limits = [undefined, null, "", "0", "-1", "1.5", " 5", "1e3", "NaN", "Infinity", "9007199254740991", "9007199254740992", "0100000", "10", 1000, 10, 0, 1.5, "٣"];
  const lengths = ["", "0", "5", "abc", "-1", "+5", "1.5", "262144", "262145", "9007199254740992", "00000000000000000000001"];
  const events = (event: object) => JSON.stringify({ ...BATCH, events: [event] });
  return [
    { name: "health", url: "https://gw.test/?x=1", init: {} },
    { name: "post to health", url: "https://gw.test/", init: post(valid) },
    { name: "other path", url: "https://gw.test/v1/telemetry/", init: post(valid) },
    { name: "query", url: "https://gw.test/v1/telemetry?x#y", init: post(valid) },
    { name: "get", init: {} },
    { name: "put", init: { ...post(valid), method: "PUT" } },
    { name: "configured path", url: "https://gw.test/in", init: post(valid), env: { TELEMETRY_PATH: "/in" } },
    { name: "empty path", init: post(valid), env: { TELEMETRY_PATH: "" } },
    { name: "null path", init: post(valid), env: { TELEMETRY_PATH: null } },
    { name: "no type", init: { method: "POST", body: new Uint8Array(3) } },
    { name: "text", init: post(valid, { "content-type": "text/plain" }) },
    { name: "charset", init: post(valid, { "content-type": "application/json; charset=x" }) },
    { name: "no body", init: { method: "POST", headers: { "content-type": "application/json" } } },
    { name: "empty body", init: post("") },
    { name: "byte order mark", init: post("\ufeff" + valid) },
    { name: "two byte order marks", init: post("\ufeff\ufeff" + valid) },
    { name: "invalid text", init: post(new Uint8Array([0x7b, 0xff])) },
    { name: "encoded half pair", init: post(new Uint8Array([0x22, 0xed, 0xa0, 0x80, 0x22])) },
    { name: "deep lists", init: post("[".repeat(100_000)) },
    { name: "deep closed lists", init: post("[".repeat(100_000) + "]".repeat(100_000)) },
    { name: "deep field", init: post(valid.replace('"ts":1', '"ts":1,"tool":' + "[".repeat(50_000) + "]".repeat(50_000))) },
    { name: "exact size", init: post(valid.padEnd(262144)) },
    { name: "one byte more", init: post(valid.padEnd(262145)) },
    { name: "no key", init: post(valid), env: { POSTHOG_KEY: undefined } },
    { name: "default host", init: post(valid), env: { POSTHOG_HOST: undefined } },
    { name: "all fields", init: post(events({ cve: ["CVE-2021-44228"], text: 'a"\\\n\u0001\u2028\ud800é', source: "event", type: "telemetry.drop", ts: 1718880000.1239, event_type: "tool.call", cost_usd: 1e-7, duration_ms: 1e21, tokens: -0 })) },
    { name: "other source", init: post(events({ type: "tool.call", ts: 0, source: "event" })) },
    { name: "drop without source", init: post(events({ type: "telemetry.drop", ts: 0 })) },
    ...[8640000000000, 8640000000000.1, 253402300800, 951782400, 951868799.9999, 4107542399].map((ts) => ({ name: `time ${ts}`, init: post(events({ type: "tool.call", ts })) })),
    ...limits.map((limit) => ({ name: `limit ${limit}`, init: post(valid), env: { MAX_BODY_BYTES: limit } })),
    ...lengths.map((length) => ({ name: `length ${length}`, init: post(valid, { "content-length": length }) })),
  ];
}
