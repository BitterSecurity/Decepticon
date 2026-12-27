import type { ClientConfig } from "@langchain/langgraph-sdk";

/** The installation token belongs only to the host API or its Compose service. */
export function localQuantumOrigin(apiUrl: string): boolean {
  try {
    const url = new URL(apiUrl);
    if (url.protocol !== "http:" && url.protocol !== "https:") return false;
    if (url.username || url.password) return false;
    const host = url.hostname.toLowerCase();
    return host === "localhost" || host === "[::1]" || /^127(?:\.\d{1,3}){3}$/.test(host)
      || (host === "langgraph" && url.port === "2024");
  } catch {
    return false;
  }
}

/** Remote API credentials must be configured explicitly, apart from the installation token. */
export function apiKeyForApiUrl(apiUrl: string): string | null {
  if (localQuantumOrigin(apiUrl)) {
    return process.env.DECEPTICON_QUANTUM_API_TOKEN?.trim()
      || process.env.LANGGRAPH_API_KEY?.trim()
      || process.env.QUANTUM_AGENT_API_KEY?.trim()
      || null;
  }
  return process.env.DECEPTICON_QUANTUM_REMOTE_API_TOKEN?.trim() || null;
}

export function apiAuthHeaders(apiUrl: string): Record<string, string> {
  const token = apiKeyForApiUrl(apiUrl);
  return token ? { "x-api-key": token } : {};
}

/** The SDK follows redirects by default; preserve the key only on the intended origin. */
export function quantumClientConfig(apiUrl: string): ClientConfig {
  const origin = new URL(apiUrl).origin;
  return {
    apiUrl,
    apiKey: apiKeyForApiUrl(apiUrl),
    onRequest: (url, init) => {
      if (url.origin !== origin) throw new Error("Quantum API request changed origin");
      return { ...init, redirect: "manual" };
    },
  };
}
