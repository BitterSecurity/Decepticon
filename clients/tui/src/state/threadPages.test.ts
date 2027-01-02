import { expect, it } from "vitest";
import { checkPage } from "./threadPages.js";

it("keeps the lower bound when a later page omits both headers", () => {
  const first = checkPage({ offset: 0, limit: 100, length: 100, minimumTotal: 0, next: "100", total: null });
  expect(first).toEqual({ minimumTotal: 101, nextOffset: 99 });
  const tail = { offset: 99, limit: 100, minimumTotal: first.minimumTotal, next: null, total: null };
  // The overlapping row alone cannot account for the promised 101st entry.
  expect(() => checkPage({ ...tail, length: 1 })).toThrow("Invalid session page");
  expect(checkPage({ ...tail, length: 2 }).nextOffset).toBeUndefined();
});
