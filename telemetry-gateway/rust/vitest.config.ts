import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

// Runs the Worker tests of the TypeScript gateway on the compiled one, and
// compares both. Needs dist/ from build.sh.
export default defineConfig({
  root: here(".."),
  test: {
    environment: "node",
    include: ["test/worker.test.ts", "rust/test/**/*.test.ts"],
    alias: [{ find: /^\.\.\/src\/index$/, replacement: here("./test/worker.ts") }],
  },
});
