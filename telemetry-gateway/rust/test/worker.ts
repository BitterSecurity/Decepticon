// The compiled Worker, loaded from its file because Node cannot import a
// WebAssembly module the way the Workers runtime does.
import { readFileSync } from "node:fs";
import type { Env } from "../../src/index";
import { fetch, initSync } from "../dist/gateway.js";

export type { Env };

initSync({ module: readFileSync(new URL("../dist/gateway_bg.wasm", import.meta.url)) });

export default {
  fetch: (request: Request, env: Env): Promise<Response> => fetch(request, env),
};
