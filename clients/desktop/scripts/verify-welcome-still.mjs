import { readFileSync, readdirSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";

/** MS Choi felt skink — must match Manul `decepticon-motion/still.png` (no body text, transparent). */
const EXPECTED_SHA256 = "4f0dd06c0b0ef50c9931b59cdc234914524ab570f7c5c3a5b62580f13778834c";

const root = join(import.meta.dirname, "..");
const source = join(root, "src", "assets", "companion", "decepticon-motion", "still.png");
const distDir = join(root, "dist", "assets");

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

const sourceHash = sha256(source);
if (sourceHash !== EXPECTED_SHA256) {
  console.error(`verify-welcome-still: source still.png hash mismatch\n  got  ${sourceHash}\n  want ${EXPECTED_SHA256}`);
  process.exit(1);
}

const bundled = readdirSync(distDir).filter(name => /^still-[A-Za-z0-9_-]+\.png$/.test(name));
if (bundled.length !== 1) {
  console.error(`verify-welcome-still: expected exactly one bundled still-*.png, found ${bundled.length}:`, bundled.join(", "));
  process.exit(1);
}
const bundlePath = join(distDir, bundled[0]);
const bundleHash = sha256(bundlePath);
if (bundleHash !== EXPECTED_SHA256) {
  console.error(`verify-welcome-still: dist still asset hash mismatch (${bundled[0]})\n  got  ${bundleHash}\n  want ${EXPECTED_SHA256}`);
  process.exit(1);
}

console.log("verify-welcome-still: ok", bundled[0], sourceHash.slice(0, 12));