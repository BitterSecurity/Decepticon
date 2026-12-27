/**
 * Header helper for raw fetch calls to the local Quantum/LangGraph API.
 * The @langchain/langgraph-sdk clients read LANGGRAPH_API_KEY themselves;
 * direct fetches use the same key or the launcher's dedicated token.
 */
export function apiAuthHeaders(): Record<string, string> {
  const token = (
    process.env.DECEPTICON_QUANTUM_API_TOKEN ||
    process.env.LANGGRAPH_API_KEY ||
    process.env.QUANTUM_AGENT_API_KEY ||
    ""
  ).trim();
  return token ? { "x-api-key": token } : {};
}
