import { createHash, randomUUID } from "node:crypto";
import { closeSync, constants, fstatSync, linkSync, lstatSync, mkdirSync, openSync, readdirSync, readSync, unlinkSync, writeFileSync, type Stats } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { z } from "zod";
import { runtimeWorkspace } from "./runtimeWorkspace.js";

const MAX_BOOKMARKS = 100;
const MAX_FILE_BYTES = 32_768;
const SNAPSHOT_NAME = /^(\d{16})\.json$/;
const STAGING_NAME = /^\.[\da-f-]{36}\.tmp$/;
export const blueIncidentId = z.string().min(1).max(128).regex(/^[a-zA-Z0-9_.:-]+$/);
const bookmarkFile = z.strictObject({
  version: z.literal(1), revision: z.int().positive(), scope: z.string(), ids: z.array(blueIncidentId).max(MAX_BOOKMARKS),
});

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
  return { key, path: join(base, "blue-bookmarks", key) };
}

function requireBookmarkPrivacy(): void {
  if (process.platform === "win32" || typeof process.getuid !== "function") {
    throw new Error("Blue bookmarks are unavailable: private ownership cannot be verified on this platform.");
  }
}

function ownerPrivate(stat: Stats): boolean {
  return typeof process.getuid === "function" && stat.uid === process.getuid() && (stat.mode & 0o077) === 0;
}

function privateDirectory(path: string): boolean {
  const entry = lstatSync(path, { throwIfNoEntry: false });
  if (!entry) return false;
  if (!entry.isDirectory() || !ownerPrivate(entry)) throw new Error("Blue bookmark directory is not private.");
  return true;
}

// A published snapshot can still have its staging name if the writer is
// running or was interrupted. Reject other hard links, including outside
// the scope, by accounting for both names inside this private directory.
function hasStagingAlias(scope: BookmarkScope, opened: Stats): boolean {
  return readdirSync(scope.path).some((name) => {
    if (!STAGING_NAME.test(name)) return false;
    const alias = lstatSync(join(scope.path, name), { throwIfNoEntry: false });
    return alias?.isFile() && alias.dev === opened.dev && alias.ino === opened.ino;
  });
}

function readSnapshotIds(scope: BookmarkScope, path: string, revision: number): Set<string> {
  // Validate the descriptor before reading. Where O_NOFOLLOW is unavailable,
  // also reject links by comparing the directory entry with the open file.
  const noFollow = constants.O_NOFOLLOW ?? 0;
  const fd = openSync(path, constants.O_RDONLY | noFollow | (constants.O_NONBLOCK ?? 0));
  try {
    const opened = fstatSync(fd);
    if (!opened.isFile() || !ownerPrivate(opened) || opened.size > MAX_FILE_BYTES) throw new Error();
    if (opened.nlink !== 1 &&
        (opened.nlink !== 2 || (!hasStagingAlias(scope, opened) && fstatSync(fd).nlink !== 1))) throw new Error();
    if (noFollow === 0) {
      const entry = lstatSync(path);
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
    if (length !== opened.size || after.size !== opened.size || after.mtimeMs !== opened.mtimeMs ||
        !ownerPrivate(after) ||
        (after.ctimeMs !== opened.ctimeMs && !(opened.nlink === 2 && after.nlink === 1))) throw new Error();
    const stored = bookmarkFile.parse(JSON.parse(bytes.toString("utf8", 0, length)));
    const ids = new Set(stored.ids);
    if (stored.scope !== scope.key || stored.revision !== revision || ids.size !== stored.ids.length) throw new Error();
    return ids;
  } finally {
    closeSync(fd);
  }
}

function readSnapshot(scope: BookmarkScope): { revision: number; ids: Set<string> } {
  try {
    let revision = 0;
    let latest: string | undefined;
    if (privateDirectory(dirname(scope.path)) && privateDirectory(scope.path)) {
      for (const name of readdirSync(scope.path)) {
        const match = SNAPSHOT_NAME.exec(name);
        if (!match) continue;
        const candidate = Number(match[1]);
        if (!Number.isSafeInteger(candidate) || candidate < 1) throw new Error();
        if (candidate > revision) {
          revision = candidate;
          latest = name;
        }
      }
    }
    return { revision, ids: latest ? readSnapshotIds(scope, join(scope.path, latest), revision) : new Set() };
  } catch {
    throw new Error("Blue bookmark file is damaged, unsafe, or belongs to another workspace; it was not changed.");
  }
}

export function readBlueBookmarks(scope: BookmarkScope): Set<string> {
  requireBookmarkPrivacy();
  return readSnapshot(scope).ids;
}

export function setBlueBookmark(scope: BookmarkScope, id: string, saved: boolean): void {
  requireBookmarkPrivacy();
  if (!blueIncidentId.safeParse(id).success) throw new Error("Invalid Blue incident ID.");
  const { revision, ids } = readSnapshot(scope);
  if (ids.has(id) === saved) return;
  if (saved && ids.size === MAX_BOOKMARKS) throw new Error(`Bookmark limit reached (${MAX_BOOKMARKS}); remove one first.`);
  if (revision === Number.MAX_SAFE_INTEGER) throw new Error("Blue bookmark revision limit reached.");
  if (saved) ids.add(id);
  else ids.delete(id);

  const directory = dirname(scope.path);
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  if (!privateDirectory(directory)) throw new Error("Blue bookmark directory is missing.");
  mkdirSync(scope.path, { recursive: true, mode: 0o700 });
  if (!privateDirectory(scope.path)) throw new Error("Blue bookmark directory is missing.");

  const next = revision + 1;
  const destination = join(scope.path, `${String(next).padStart(16, "0")}.json`);
  const temporary = join(scope.path, `.${randomUUID()}.tmp`);
  const contents = JSON.stringify({ version: 1, revision: next, scope: scope.key, ids: [...ids] });
  const fd = openSync(temporary, "wx", 0o600);
  try {
    writeFileSync(fd, contents);
    // Every writer of the same revision claims the same next name. The link
    // publishes a complete snapshot or fails without replacing any entry.
    try {
      linkSync(temporary, destination);
    } catch (error) {
      if (error instanceof Error && "code" in error && error.code === "EEXIST") {
        throw new Error("Blue bookmark store changed; this update was not applied. Retry the command.");
      }
      throw error;
    }
  } finally {
    try { unlinkSync(temporary); }
    finally { closeSync(fd); }
  }
}
