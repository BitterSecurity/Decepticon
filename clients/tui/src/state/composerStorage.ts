import { createHash, randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import { TextDecoder } from "node:util";

export interface ComposerMemory {
  readonly draft: string;
  readonly history: readonly string[];
}

export function composerPath(engagement: string): string {
  const scope = `${process.env.DECEPTICON_API_URL ?? "http://localhost:2024"}\n${engagement}`;
  return join(process.env.DECEPTICON_STATE_DIR || process.env.DECEPTICON_HOME || join(homedir(), ".decepticon"), "composer", `${createHash("sha256").update(scope).digest("hex")}.json`);
}

function readDraftFile(path: string): Buffer | undefined {
  try {
    return readFileSync(path);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return undefined;
    throw error;
  }
}

function decodeDraft(bytes: Buffer | undefined): ComposerMemory {
  if (bytes === undefined) return { draft: "", history: [] };
  // A lossy decode could silently overwrite an unreadable draft on the next save.
  const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  const value: unknown = JSON.parse(decoder.decode(bytes));
  if (typeof value === "object" && value !== null && "draft" in value && typeof value.draft === "string"
    && "history" in value && Array.isArray(value.history) && value.history.every((item: unknown) => typeof item === "string")) {
    return { draft: value.draft, history: value.history };
  }
  throw new TypeError("Invalid composer state");
}

export function loadComposer(path: string): ComposerMemory {
  return decodeDraft(readDraftFile(path));
}

export function openComposer(path: string) {
  let bytes = readDraftFile(path);
  const memory = decodeDraft(bytes);
  let saved = JSON.stringify(memory);

  function save(next: ComposerMemory, phase: "edit" | "close" = "edit"): string | undefined {
    const encoded = JSON.stringify(next);
    if (saved === encoded) return;
    // Detect external edits since the last read or successful save, including deletion.
    const current = readDraftFile(path);
    if (current === undefined ? bytes !== undefined : !bytes?.equals(current)) {
      if (phase === "close" && next.draft) {
        // Never overwrite another draft or duplicate input history in the recovery copy.
        const recovery = `${path}.conflict-${randomUUID()}.json`;
        writeFileSync(recovery, JSON.stringify({ draft: next.draft, history: [] }), {
          flag: "wx", mode: 0o600,
        });
        return basename(recovery);
      }
      throw new Error("The saved draft changed. Copy your edits before reopening it.");
    }
    writeDraftFile(path, encoded);
    bytes = Buffer.from(encoded);
    saved = encoded;
  }
  return { path, memory, save };
}

export function saveComposer(path: string, memory: ComposerMemory): void {
  writeDraftFile(path, JSON.stringify(memory));
}

function writeDraftFile(path: string, encoded: string): void {
  mkdirSync(join(path, ".."), { recursive: true, mode: 0o700 });
  const temp = `${path}.${process.pid}.tmp`;
  writeFileSync(temp, encoded, { mode: 0o600 });
  renameSync(temp, path);
}
