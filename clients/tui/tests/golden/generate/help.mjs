// Records the original's /help text.
// Copy into clients/cli after `npm run build`, then: node help.mjs > help.txt
import { findCommand } from "./dist/commands/registry.js";
findCommand("help").execute("", { addSystemEvent: (text) => process.stdout.write(text) });
