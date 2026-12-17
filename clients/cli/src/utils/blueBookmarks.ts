import { createHash, randomUUID } from "node:crypto";
import { closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readSync, renameSync, rmSync, writeFileSync, type Stats } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { z } from "zod";
import { runtimeWorkspace } from "./runtimeWorkspace.js";

const MAX_BOOKMARKS = 100;
const MAX_FILE_BYTES = 32_768;
export const blueIncidentId = z.string().min(1).max(128).regex(/^[a-zA-Z0-9_.:-]+$/);
const bookmarkFile = z.strictObject({ version: z.literal(1), scope: z.string(), ids: z.array(blueIncidentId).max(MAX_BOOKMARKS) });

interface BookmarkScope {
  readonly key: string;
  readonly path: string;
}

export function blueBookmarkScope(): BookmarkScope | null {
  const engagement = process.env.DECEPTICON_ENGAGEMENT?.trim();
  if (!engagement) return null;
  const workspace = resolve(process.env.DECEPTICON_WORKSPACE_PATH || runtimeWorkspace());
  const blueWorkspace = process.env.DECEPTICON_BLUE_WORKSPACE?.trim();
  const key = createHash("sha256").update(JSON.stringify([engagement, workspace, blueWorkspace ? resolve(blueWorkspace) : null])).digest("hex");
  const base = process.env.DECEPTICON_STATE_DIR ?? process.env.DECEPTICON_HOME ?? join(homedir(), ".decepticon");
  return { key, path: join(base, "blue-bookmarks", `${key}.json`) };
}

function ownerPrivate(stat: Stats): boolean {
  const uid = process.getuid?.();
  return uid === undefined || (stat.uid === uid && (stat.mode & 0o077) === 0);
}

export function readBlueBookmarks(scope: BookmarkScope): Set<string> {
  let fd: number | undefined;
  try {
    const folder = lstatSync(dirname(scope.path));
    if (!folder.isDirectory() || !ownerPrivate(folder)) throw new Error();
    // Open without following links where supported, then validate the actual
    // open file. On platforms without O_NOFOLLOW, verify the directory entry
    // still refers to that handle before reading anything.
    const noFollow = constants.O_NOFOLLOW ?? 0;
    fd = openSync(scope.path, constants.O_RDONLY | noFollow | (constants.O_NONBLOCK ?? 0));
    const opened = fstatSync(fd);
    if (!opened.isFile() || opened.nlink !== 1 || !ownerPrivate(opened) || opened.size > MAX_FILE_BYTES) throw new Error();
    if (noFollow === 0) {
      const entry = lstatSync(scope.path);
      if (!entry.isFile() || entry.dev !== opened.dev || entry.ino !== opened.ino) throw new Error();
    }
    const bytes = Buffer.allocUnsafe(opened.size + 1);
    let length = 0;
    while (length < bytes.length) {
      const count = readSync(fd, bytes, length, bytes.length - length, null);
      if (count === 0) break;
      length += count;
    }
    const after = fstatSync(fd);
    if (length !== opened.size || after.size !== opened.size || after.mtimeMs !== opened.mtimeMs || after.ctimeMs !== opened.ctimeMs) throw new Error();
    const stored = bookmarkFile.parse(JSON.parse(bytes.toString("utf8", 0, length)));
    const ids = new Set(stored.ids);
    if (stored.scope !== scope.key || ids.size !== stored.ids.length) throw new Error();
    return ids;
  } catch (error) {
    if (fd === undefined && error instanceof Error && "code" in error && error.code === "ENOENT" &&
        lstatSync(scope.path, { throwIfNoEntry: false }) === undefined) return new Set();
    throw new Error("Blue bookmark file is damaged, unsafe, or belongs to another workspace; it was not changed.");
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

export function setBlueBookmark(scope: BookmarkScope, id: string, saved: boolean): void {
  if (!blueIncidentId.safeParse(id).success) throw new Error("Invalid Blue incident ID.");
  const ids = readBlueBookmarks(scope);
  if (ids.has(id) === saved) return;
  if (saved && ids.size === MAX_BOOKMARKS) throw new Error(`Bookmark limit reached (${MAX_BOOKMARKS}); remove one first.`);
  if (saved) ids.add(id);
  else ids.delete(id);
  const temporary = `${scope.path}.${randomUUID()}.tmp`;
  const directory = dirname(scope.path);
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  const folder = lstatSync(directory);
  if (!folder.isDirectory() || !ownerPrivate(folder)) throw new Error("Blue bookmark directory is not private.");
  try {
    writeFileSync(temporary, JSON.stringify({ version: 1, scope: scope.key, ids: [...ids] }), { mode: 0o600, flag: "wx" });
    renameSync(temporary, scope.path);
  }
  finally { rmSync(temporary, { force: true }); }
}
