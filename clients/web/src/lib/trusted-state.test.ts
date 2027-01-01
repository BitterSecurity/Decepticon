import { test } from "node:test";
import assert from "node:assert/strict";
import { trustedApprovalsDir } from "./trusted-state";

const ROOT = "/run/decepticon/trusted";

function withEnv(values: Record<string, string | undefined>, fn: () => void) {
  const previous: Record<string, string | undefined> = {};
  for (const [key, value] of Object.entries(values)) {
    previous[key] = process.env[key];
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  try {
    fn();
  } finally {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

test("trusted approvals stay under the configured root for the bound engagement", () => {
  withEnv(
    {
      DECEPTICON_TRUSTED_STATE_ROOT: ROOT,
      DECEPTICON_TRUSTED_ENGAGEMENT: "demo",
    },
    () => {
      assert.equal(trustedApprovalsDir("demo"), `${ROOT}/demo/approvals`);
    },
  );
});

test("trusted approvals fail closed when the bound engagement does not match", () => {
  withEnv(
    {
      DECEPTICON_TRUSTED_STATE_ROOT: ROOT,
      DECEPTICON_TRUSTED_ENGAGEMENT: "demo",
    },
    () => {
      assert.throws(
        () => trustedApprovalsDir("other"),
        /bound to a different engagement/,
      );
    },
  );
});

test("trusted approvals are unused when the trusted root is unset", () => {
  withEnv(
    {
      DECEPTICON_TRUSTED_STATE_ROOT: undefined,
      DECEPTICON_TRUSTED_ENGAGEMENT: "demo",
    },
    () => {
      assert.equal(trustedApprovalsDir("demo"), null);
    },
  );
});
