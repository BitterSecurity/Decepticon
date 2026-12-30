import { randomUUID } from "node:crypto";
import { lchown, link, lstat, mkdir, open, readFile, unlink } from "node:fs/promises";
import path from "node:path";

const ENGAGEMENT_LABEL = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

function configuredLocation(name: "DECEPTICON_TRUSTED_STATE_DIR" | "DECEPTICON_TRUSTED_STATE_ROOT"): string | null {
  const value = process.env[name];
  if (value === undefined) return null;
  const location = value.trim();
  if (!location || !path.isAbsolute(location)) {
    throw new Error(`${name} must be a nonempty absolute path.`);
  }
  return location;
}

// The installed TUI runs as root for its Docker control commands, while the
// agent runs as the host owner. Keep files it publishes on host binds readable
// by that non-root agent and by the host launcher on its next start.
export async function setTrustedHostOwner(location: string): Promise<void> {
  if (!("DECEPTICON_TRUSTED_STATE_ROOT" in process.env) && !("DECEPTICON_TRUSTED_STATE_DIR" in process.env)) return;
  if (process.getuid?.() !== 0) return;
  const user = process.env.DECEPTICON_RUNTIME_USER;
  if (!user || !/^[1-9][0-9]*:[1-9][0-9]*$/.test(user)) {
    throw new Error("Root TUI scope import requires a non-root DECEPTICON_RUNTIME_USER UID:GID.");
  }
  const [uid, gid] = user.split(":").map(Number);
  if (!Number.isSafeInteger(uid) || !Number.isSafeInteger(gid)) {
    throw new Error("DECEPTICON_RUNTIME_USER UID:GID is outside the safe numeric range.");
  }
  const info = await lstat(location);
  if (info.isSymbolicLink()) throw new Error("Refusing to assign ownership through a symlink.");
  await lchown(location, uid, gid);
}

export function trustedStateDir(workspacePath: string): string | null {
  const explicit = configuredLocation("DECEPTICON_TRUSTED_STATE_DIR");
  const root = configuredLocation("DECEPTICON_TRUSTED_STATE_ROOT");
  if (explicit) return explicit;
  if (!root) return null;
  const bound = process.env.DECEPTICON_RUNTIME_ENGAGEMENT?.trim();
  if (bound) {
    if (!ENGAGEMENT_LABEL.test(bound)) {
      throw new Error("Invalid DECEPTICON_RUNTIME_ENGAGEMENT for trusted state.");
    }
    return path.join(root, bound);
  }
  const normalized = workspacePath.replace(/\\/g, "/").replace(/\/+$/, "") || "/";
  if (normalized.startsWith("/workspace/")) {
    const name = normalized.slice("/workspace/".length);
    if (!name.includes("/") && ENGAGEMENT_LABEL.test(name)) return path.join(root, name);
    throw new Error("Workspace is not a valid engagement binding for trusted state.");
  }
  throw new Error("Trusted state for this workspace requires DECEPTICON_RUNTIME_ENGAGEMENT.");
}

async function readMatchingTrusted(destination: string, raw: Buffer): Promise<void> {
  const existing = await readFile(destination);
  if (!existing.equals(raw)) {
    throw new Error("Trusted RoE already exists with different bytes; refusing to overwrite authorization.");
  }
}

export async function publishTrustedRoe(workspacePath: string, raw: Buffer): Promise<void> {
  const directory = trustedStateDir(workspacePath);
  if (!directory) return;
  const destination = path.join(directory, "roe.json");
  await mkdir(directory, { recursive: true, mode: 0o700 });
  await setTrustedHostOwner(directory);
  try {
    const info = await lstat(destination);
    if (info.isSymbolicLink() || !info.isFile()) {
      throw new Error("Trusted RoE path is not a regular file.");
    }
    await readMatchingTrusted(destination, raw);
    await setTrustedHostOwner(destination);
    return;
  } catch (error) {
    if (!(error instanceof Error && "code" in error && error.code === "ENOENT")) throw error;
  }
  const temporary = path.join(directory, `.roe-${randomUUID()}`);
  const output = await open(temporary, "wx", 0o600);
  try {
    await output.writeFile(raw);
    await output.sync();
  } finally {
    await output.close();
  }
  try {
    await link(temporary, destination);
    await setTrustedHostOwner(destination);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "EEXIST") {
      await readMatchingTrusted(destination, raw);
      await setTrustedHostOwner(destination);
    } else {
      throw error;
    }
  } finally {
    await unlink(temporary).catch(() => undefined);
  }
}
