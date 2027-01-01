import path from "node:path";

const ENGAGEMENT_LABEL = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

export function trustedApprovalsDir(engagementName: string): string | null {
  const root = process.env.DECEPTICON_TRUSTED_STATE_ROOT;
  if (root === undefined) return null;
  const location = root.trim();
  if (!location || !path.isAbsolute(location)) {
    throw new Error("DECEPTICON_TRUSTED_STATE_ROOT must be a nonempty absolute path.");
  }
  if (!ENGAGEMENT_LABEL.test(engagementName)) {
    throw new Error("Invalid engagement binding for trusted state.");
  }
  return path.join(location, engagementName, "approvals");
}
