import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const dist = join(import.meta.dirname, "..", "dist", "assets");
const js = readdirSync(dist).find(name => /^index-.*\.js$/.test(name));
if (!js) {
  console.error("verify-shell-marker: missing dist/assets/index-*.js — run vite build");
  process.exit(1);
}
const bundle = readFileSync(join(dist, js), "utf8");
const markers = ["desktop-companion-selector", "data-welcome-skink", "data-felt-motion", "desktop-composer-mode", "desktop-rail-home-button", "Decepticon execution mode", "manul-saas-optical-underlay"];
const missing = markers.filter(m => !bundle.includes(m));
if (missing.length) {
  console.error("verify-shell-marker: bundle missing", missing.join(", "));
  process.exit(1);
}
const forbidden = ["idle.webp", "FeltMotionPortrait", "idleFeltMotion"];
const leaked = forbidden.filter(m => bundle.includes(m));
if (leaked.length) {
  console.error("verify-shell-marker: welcome must not ship motion stack:", leaked.join(", "));
  process.exit(1);
}
console.log("verify-shell-marker: ok", js);