/** Check a saved conversation page before any local filtering. */
export const invalidPage = "Invalid session page. Refresh the session list.";

function pageNumber(raw: string | null): number | undefined {
  if (raw === null) return undefined;
  const value = Number(raw);
  if (!/^\d+$/.test(raw) || !Number.isSafeInteger(value)) throw new Error(invalidPage);
  return value;
}

interface Page {
  offset: number;
  limit: number;
  length: number;
  minimumTotal: number;
  next: string | null;
  total: string | null;
}

export function checkPage(page: Page) {
  const { offset, limit, length } = page;
  if (length > limit) throw new Error(invalidPage);
  const end = offset + length;
  const next = pageNumber(page.next);
  const total = pageNumber(page.total);

  // QuantumAgent reports a lower bound (end + 1) while more rows exist.
  let minimumTotal = page.minimumTotal;
  if (next !== undefined && (next !== end || length !== limit)) throw new Error(invalidPage);
  if (next !== undefined) minimumTotal = Math.max(minimumTotal, end + 1);
  if (total !== undefined && total < Math.max(minimumTotal, end)) throw new Error(invalidPage);
  minimumTotal = total ?? minimumTotal;
  if (length < limit && end < minimumTotal) throw new Error(invalidPage);

  // Repeat the boundary row even when a legacy server omits headers.
  const nextOffset = length < limit || end === total ? undefined : end - 1;
  return { minimumTotal, nextOffset };
}
