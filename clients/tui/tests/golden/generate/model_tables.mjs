// Converts the model tables. Copy into clients/cli after `npm run build`, then:
// node model_tables.mjs <crate>/src/commands/model
import { writeFileSync, readFileSync } from "node:fs";
import { CONFIGURED_MODEL_ROUTES } from "./dist/commands/configuredModelRoutes.js";
import { CURRENT_PROD_MODELS } from "./dist/commands/currentProdModels.js";
const out = process.argv[2];
const list = (v) => `&[${v.map((x) => JSON.stringify(x)).join(", ")}]`;
writeFileSync(`${out}/routes.rs`, `//! Environment names each catalog route needs; never values.
//! Converted from the generated \`configuredModelRoutes.ts\`.

#[rustfmt::skip]
pub const CONFIGURED_MODEL_ROUTES: &[(&str, &[&str])] = &[
${Object.entries(CONFIGURED_MODEL_ROUTES).map(([k, v]) => `    (${JSON.stringify(k)}, ${list(v)}),`).join("\n")}
];
`);
// The hand-written groups come from model.ts itself.
const source = readFileSync("dist/commands/model.js", "utf8");
const start = source.indexOf("const SUPPORTED_MODELS = {");
const body = source.slice(start, source.indexOf("\n};", start) + 3).replace("const SUPPORTED_MODELS =", "return");
const supported = new Function("CURRENT_PROD_MODELS", body)({});
const table = (name, doc, groups) => `/// ${doc}
#[rustfmt::skip]
pub const ${name}: &[(&str, &[&str])] = &[
${Object.entries(groups).map(([k, v]) => `    (${JSON.stringify(k)}, ${list(v)}),`).join("\n")}
];
`;
writeFileSync(`${out}/catalog.rs`, `//! Model IDs offered by \`/model\`, by provider.

${table("SUPPORTED_MODELS", "Converted from `model.ts`.", supported)}
${table("CURRENT_PROD_MODELS", "Converted from the generated `currentProdModels.ts`.", CURRENT_PROD_MODELS)}`);
