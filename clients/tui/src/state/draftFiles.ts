import { randomUUID } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname } from "node:path";

export function readDraftFile(path: string): Buffer | undefined {
  try {
    return readFileSync(path);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return undefined;
    throw error;
  }
}

function writeNewFile(path: string, encoded: string): void {
  // Only remove files we created. A failed exclusive open leaves the other file intact.
  const file = openSync(path, "wx", 0o600);
  try {
    try { writeFileSync(file, encoded); }
    finally { closeSync(file); }
  } catch (error) {
    rmSync(path, { force: true });
    throw error;
  }
}

export function writeDraftFile(path: string, encoded: string): void {
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const temp = `${path}.${randomUUID()}.tmp`;
  writeNewFile(temp, encoded);
  try {
    renameSync(temp, path);
  } catch (error) {
    rmSync(temp, { force: true });
    throw error;
  }
}

export function writeRecoveryFile(path: string, encoded: string): string {
  const recovery = `${path}.conflict-${randomUUID()}.json`;
  writeNewFile(recovery, encoded);
  return basename(recovery);
}
