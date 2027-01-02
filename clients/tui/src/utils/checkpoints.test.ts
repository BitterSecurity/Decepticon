import { readFileSync } from "node:fs";
import type { ThreadState } from "@langchain/langgraph-sdk";
import { expect, it } from "vitest";
import { checkSavedState } from "./threadStore.js";

const source = new URL("../../../../contracts/history/checkpoints.json", import.meta.url);
const cases: { name: string; valid: boolean; fields: Record<string, unknown> }[] =
  JSON.parse(readFileSync(source, "utf8"));

it.each(cases)("saved checkpoint $name", ({ valid, fields }) => {
  expect(typeof valid).toBe("boolean");
  expect(fields).toBeTypeOf("object");
  const thread = { threadId: "saved", assistantId: "test", lastUsed: "", title: "", legacyMetadata: false };
  const values = { messages: [{ type: "human", content: "saved 📚" }] };
  const check = () => checkSavedState(thread, { ...fields, values } as ThreadState);
  if (valid) expect(check).not.toThrow();
  else expect(check).toThrow("Session identity mismatch");
});
