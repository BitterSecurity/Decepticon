export interface WorkView {
  id: string;
  title: string;
  state: string;
  created_at: string;
}

export interface MetricsView {
  total_works: number;
  by_state: Record<string, number>;
  recent: WorkView[];
}

const BASE = import.meta.env.VITE_WORK_SERVER_URL ?? "http://127.0.0.1:8420";
const TOKEN_KEY = "decepticon-work-auth";

export function getToken(): string {
  return localStorage.getItem(TOKEN_KEY) ?? "";
}

export function setToken(token: string): void {
  localStorage.setItem(TOKEN_KEY, token.trim());
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const res = await fetch(`${BASE}${path}`, {
    ...init,
    headers: {
      "content-type": "application/json",
      "x-decepticon-work-auth": getToken(),
      ...(init.headers ?? {}),
    },
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json() as Promise<T>;
}

export const getMetrics = () => request<MetricsView>("/v1/metrics");
export const listWorks = () => request<WorkView[]>("/v1/works?limit=100");

export const createWork = (firstMessage: string) =>
  request<WorkView>("/v1/works", {
    method: "POST",
    body: JSON.stringify({
      request_id: crypto.randomUUID(),
      first_message: firstMessage,
    }),
  });
