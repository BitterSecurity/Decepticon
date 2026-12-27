/**
 * Whether the connected server has an assistant registered for a graph.
 *
 * The Rust Quantum server registers a closed set of built-in graphs and
 * does not (yet) discover external ones, so `autobot` may be absent even
 * though the CLI offers `/mode blue`. Callers must treat a `false` result
 * as "do not commit the mode switch" rather than letting the first Blue
 * turn fail server-side (issue #1301).
 */
import { apiAuthHeaders } from "../utils/apiAuth.js";

export async function assistantGraphRegistered(assistant: string, apiUrl: string): Promise<boolean> {
  const response = await fetch(`${apiUrl}/assistants/search`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...apiAuthHeaders(apiUrl) },
    redirect: "manual",
    body: JSON.stringify({ graph_id: assistant, limit: 10 }),
    signal: AbortSignal.timeout(10_000),
  });
  if (!response.ok) return false;
  const result: unknown = await response.json();
  if (!Array.isArray(result)) return false;
  return result.some(
    (entry) =>
      typeof entry === "object" &&
      entry !== null &&
      "graph_id" in entry &&
      entry.graph_id === assistant,
  );
}
