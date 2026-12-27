// The entry point of the Worker: it starts the WebAssembly module and hands
// every request to it.
import { fetch, initSync } from "./dist/gateway.js";
import module from "./dist/gateway_bg.wasm";

initSync({ module });

export default { fetch: (request, env) => fetch(request, env) };
