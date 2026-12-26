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

/** Server rejects first messages over this limit (work_store validate_message). */
export const MAX_FIRST_MESSAGE_BYTES = 1_048_576;
/** Server page cap for GET /v1/works (work_service MAX_PAGE_SIZE). */
export const MAX_PAGE_SIZE = 100;

const BASE = (import.meta.env.VITE_WORK_SERVER_URL ?? "http://127.0.0.1:8420").replace(/\/+$/, "");
export const WORK_SERVER_URL = BASE;

// Session-scoped on purpose: the bootstrap token must not outlive the tab in
// localStorage. In-memory fallback when Web Storage is unavailable.
const TOKEN_KEY = "decepticon-work-auth";
let memoryToken = "";

export function getToken(): string {
  try {
    return sessionStorage.getItem(TOKEN_KEY) ?? memoryToken;
  } catch {
    return memoryToken;
  }
}

export function setToken(token: string): void {
  memoryToken = token.trim();
  try {
    sessionStorage.setItem(TOKEN_KEY, memoryToken);
  } catch {
    /* storage unavailable: memoryToken still applies to this tab */
  }
}

export function clearToken(): void {
  memoryToken = "";
  try {
    sessionStorage.removeItem(TOKEN_KEY);
  } catch {
    /* nothing persisted to remove */
  }
}

export class ApiError extends Error {
  status: number;
  code: string;
  constructor(status: number, code: string) {
    super(messageFor(status, code));
    this.status = status;
    this.code = code;
  }
}

const HINTS: Record<number, string> = {
  401: "Token geçersiz veya eksik. work_server bootstrap token'ını yeniden yapıştırın.",
  404: "İstenen kayıt bulunamadı. work_server doğru dizinde mi çalışıyor?",
  409: "Çakışma: aynı istek daha önce işlendi veya durum değişti. Sayfayı yenileyin.",
  413: "İstek gövdesi çok büyük.",
  422: "Sunucu isteği işleyemedi.",
  503: "work_server hazır değil veya bağımlılığı yok. Birkaç saniye sonra tekrar deneyin.",
};

function messageFor(status: number, code: string): string {
  const hint = HINTS[status];
  const base = code && code !== "error" ? `HTTP ${status} (${code})` : `HTTP ${status}`;
  return hint ? `${base} — ${hint}` : base;
}

async function request<T>(
  path: string,
  init: RequestInit = {},
): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`${BASE}${path}`, {
      ...init,
      headers: {
        "content-type": "application/json",
        "x-decepticon-work-auth": getToken(),
        ...(init.headers ?? {}),
      },
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === "AbortError") throw e;
    throw new Error(
      "work_server'a ulaşılamadı. Sunucunun çalıştığını ve adresin doğru olduğunu kontrol edin.",
    );
  }
  if (!res.ok) {
    let code = "error";
    try {
      const body: unknown = await res.json();
      if (typeof body === "object" && body !== null && "code" in body) {
        const c = (body as { code: unknown }).code;
        if (typeof c === "string" && c) code = c;
      }
    } catch {
      /* non-JSON error body: keep generic code */
    }
    throw new ApiError(res.status, code);
  }
  return res.json() as Promise<T>;
}

export const getMetrics = (signal?: AbortSignal) =>
  request<MetricsView>("/v1/metrics", { signal });

export const listWorks = (signal?: AbortSignal) =>
  request<WorkView[]>(`/v1/works?limit=${MAX_PAGE_SIZE}&offset=0`, { signal });

export const createWork = (firstMessage: string, signal?: AbortSignal) =>
  request<WorkView>("/v1/works", {
    method: "POST",
    signal,
    body: JSON.stringify({
      request_id: crypto.randomUUID(),
      first_message: firstMessage,
    }),
  });
