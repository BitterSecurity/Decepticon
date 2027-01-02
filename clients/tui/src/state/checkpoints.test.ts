import type { ThreadState } from "@langchain/langgraph-sdk";
import { expect, it } from "vitest";
import { checkStateIdentity, SessionScopeError } from "./checkpoints.js";

it.each([
  { values: null, reason: "Invalid saved session state." },
  { values: { messages: ["private-fixture"] }, reason: "Invalid saved messages." },
  { values: { messages: [["private-fixture"]] }, reason: "Invalid saved messages." },
])("rejects malformed saved data without displaying it: $reason", ({ values, reason }) => {
  const check = () => checkStateIdentity("saved", { values } as unknown as ThreadState);
  expect(check).toThrow(SessionScopeError);
  expect(check).toThrow(reason);
  expect(check).not.toThrow("private-fixture");
});
