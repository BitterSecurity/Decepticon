import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ApiError,
  MAX_FIRST_MESSAGE_BYTES,
  WORK_SERVER_URL,
  clearToken,
  createWork,
  getMetrics,
  getToken,
  listWorks,
  setToken,
  type MetricsView,
  type WorkView,
} from "./api";
import { byteLength, formatAbsolute, formatRelative, shortId, stateMeta } from "./format";

const PAGE_SIZE = 10;
const POLL_MS = 5000;

type ConnState = "idle" | "loading" | "live" | "error";

export default function App() {
  const [appliedToken, setAppliedToken] = useState(getToken());
  const [tokenDraft, setTokenDraft] = useState(getToken());
  const [showToken, setShowToken] = useState(false);
  const [conn, setConn] = useState<ConnState>(getToken() ? "loading" : "idle");
  const [metrics, setMetrics] = useState<MetricsView | null>(null);
  const [works, setWorks] = useState<WorkView[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [updatedAt, setUpdatedAt] = useState<Date | null>(null);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [search, setSearch] = useState("");
  const [stateFilter, setStateFilter] = useState<string | null>(null);
  const [sortNewest, setSortNewest] = useState(true);
  const [page, setPage] = useState(0);
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const abortRef = useRef<AbortController | null>(null);
  const seqRef = useRef(0);
  const searchRef = useRef<HTMLInputElement>(null);
  const composerRef = useRef<HTMLTextAreaElement>(null);

  const refresh = useCallback(async () => {
    if (!appliedToken) return;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++seqRef.current;
    setConn((c) => (c === "live" ? c : "loading"));
    // Parallel fetches: a metrics failure must not hide the work list.
    const [m, w] = await Promise.allSettled([
      getMetrics(controller.signal),
      listWorks(controller.signal),
    ]);
    if (seqRef.current !== seq || controller.signal.aborted) return;
    const errors: unknown[] = [];
    if (m.status === "fulfilled") setMetrics(m.value);
    else if (m.reason?.name !== "AbortError") errors.push(m.reason);
    if (w.status === "fulfilled") setWorks(w.value);
    else if (w.reason?.name !== "AbortError") errors.push(w.reason);
    if (errors.length > 0) {
      setConn("error");
      const first = errors[0];
      setError(first instanceof Error ? first.message : "Bağlantı hatası");
      if (first instanceof ApiError && first.status === 401) {
        clearToken();
        setAppliedToken("");
        setTokenDraft("");
      }
    } else {
      setConn("live");
      setError(null);
      setUpdatedAt(new Date());
    }
  }, [appliedToken]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    if (!appliedToken || !autoRefresh) return;
    const id = setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, POLL_MS);
    return () => clearInterval(id);
  }, [refresh, autoRefresh]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const typing =
        target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable);
      if (e.key === "/" && !typing && appliedToken) {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [appliedToken]);

  useEffect(() => {
    if (!notice) return;
    const id = setTimeout(() => setNotice(null), 6000);
    return () => clearTimeout(id);
  }, [notice]);

  const connect = () => {
    const value = tokenDraft.trim();
    if (!value) {
      setError("Bağlanmak için token gerekli.");
      return;
    }
    setToken(value);
    setTokenDraft(value);
    setAppliedToken(value);
    setMetrics(null);
    setWorks([]);
    setError(null);
  };

  const disconnect = () => {
    abortRef.current?.abort();
    clearToken();
    setAppliedToken("");
    setTokenDraft("");
    setMetrics(null);
    setWorks([]);
    setError(null);
    setConn("idle");
    setUpdatedAt(null);
  };

  const bytes = useMemo(() => byteLength(draft), [draft]);
  const overLimit = bytes > MAX_FIRST_MESSAGE_BYTES;
  const canSubmit = !!appliedToken && !busy && draft.trim().length > 0 && !overLimit;

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      const created = await createWork(draft.trim());
      setDraft("");
      setSearch("");
      setStateFilter(null);
      setPage(0);
      setNotice(`Work oluşturuldu: ${created.title || created.id}`);
      await refresh();
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") return;
      setError(err instanceof Error ? err.message : "Work oluşturulamadı");
    } finally {
      setBusy(false);
    }
  };

  const filtered = useMemo(() => {
    const q = search.trim().toLocaleLowerCase("tr");
    const rows = works.filter(
      (w) =>
        (!stateFilter || w.state === stateFilter) &&
        (!q || w.title.toLocaleLowerCase("tr").includes(q) || w.id.toLowerCase().includes(q)),
    );
    return sortNewest ? rows : [...rows].reverse();
  }, [works, search, stateFilter, sortNewest]);

  const pageCount = Math.max(1, Math.ceil(filtered.length / PAGE_SIZE));
  const safePage = Math.min(page, pageCount - 1);
  const pageRows = filtered.slice(safePage * PAGE_SIZE, (safePage + 1) * PAGE_SIZE);
  const totalWorks = metrics?.total_works ?? works.length;
  const truncated = totalWorks > works.length;
  const hasFilters = search.trim() !== "" || stateFilter !== null;

  const pickState = (state: string | null) => {
    setStateFilter((cur) => (state === null || cur === state ? null : state));
    setPage(0);
  };

  const connLabel =
    conn === "live" ? "Bağlı" : conn === "loading" ? "Bağlanıyor" : conn === "error" ? "Bağlantı hatası" : "Bağlı değil";

  return (
    <div className="shell">
      <header className="topbar">
        <div className="brand">
          <span className="brand-mark" aria-hidden="true">D</span>
          <div>
            <p className="brand-name">Decepticon</p>
            <p className="brand-sub">Engagement Console</p>
          </div>
        </div>
        <div className="topbar-meta">
          <span className="server-url" title={WORK_SERVER_URL}>{WORK_SERVER_URL}</span>
          <span className={`conn-pill conn-${conn}`} role="status">
            <span className="conn-dot" aria-hidden="true" />
            {connLabel}
          </span>
          {updatedAt && conn === "live" && (
            <span className="updated">Güncellendi: {formatAbsolute(updatedAt.toISOString())}</span>
          )}
        </div>
      </header>

      <div className="layout">
        <aside className="side">
          <section className="panel" aria-labelledby="conn-title">
            <h2 id="conn-title" className="panel-title">Bağlantı</h2>
            <div className="field">
              <label htmlFor="token">work_server token</label>
              <div className="token-row">
                <input
                  id="token"
                  type={showToken ? "text" : "password"}
                  autoComplete="off"
                  value={tokenDraft}
                  onChange={(e) => setTokenDraft(e.target.value)}
                  onKeyDown={(e) => e.key === "Enter" && connect()}
                  placeholder="x-decepticon-work-auth"
                />
                <button type="button" className="btn ghost" onClick={() => setShowToken((v) => !v)}>
                  {showToken ? "Gizle" : "Göster"}
                </button>
              </div>
              <p className="hint">Yalnızca bu sekme oturumunda saklanır; sayfayı kapatınca silinir.</p>
            </div>
            <div className="row-actions">
              <button type="button" className="btn primary" onClick={connect} disabled={!tokenDraft.trim()}>
                Bağlan
              </button>
              {appliedToken && (
                <button type="button" className="btn" onClick={disconnect}>
                  Bağlantıyı kes
                </button>
              )}
            </div>
            <div className="row-actions">
              <button
                type="button"
                className="btn ghost"
                onClick={() => void refresh()}
                disabled={!appliedToken || conn === "loading"}
              >
                Yenile
              </button>
              <button
                type="button"
                className="btn ghost"
                aria-pressed={autoRefresh}
                onClick={() => setAutoRefresh((v) => !v)}
                disabled={!appliedToken}
              >
                Otomatik yenile: {autoRefresh ? "Açık" : "Kapalı"}
              </button>
            </div>
            {error && (
              <p className="alert" role="alert">
                {error}
              </p>
            )}
          </section>

          <section className="panel" aria-labelledby="new-title">
            <h2 id="new-title" className="panel-title">Yeni work</h2>
            <form onSubmit={submit}>
              <div className="field">
                <label htmlFor="first-message">İlk mesaj</label>
                <textarea
                  id="first-message"
                  ref={composerRef}
                  rows={4}
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                  placeholder="Hedef, kapsam, hariç tutulanlar ve zaman penceresi…"
                  aria-describedby="composer-meta"
                  disabled={!appliedToken}
                />
                <p id="composer-meta" className={`hint${overLimit ? " hint-error" : ""}`}>
                  {overLimit
                    ? `Limit aşıldı: ${bytes.toLocaleString("tr")} / ${MAX_FIRST_MESSAGE_BYTES.toLocaleString("tr")} bayt`
                    : `${bytes.toLocaleString("tr")} / ${MAX_FIRST_MESSAGE_BYTES.toLocaleString("tr")} bayt`}
                </p>
              </div>
              <button type="submit" className="btn primary block" disabled={!canSubmit}>
                {busy ? "Oluşturuluyor…" : "Work oluştur"}
              </button>
              {!appliedToken && <p className="hint">Oluşturmak için önce bağlanın.</p>}
            </form>
          </section>
        </aside>

        <main className="main">
          {notice && (
            <p className="notice" role="status">
              {notice}
              <button type="button" className="notice-close" aria-label="Bildirimi kapat" onClick={() => setNotice(null)}>
                ×
              </button>
            </p>
          )}

          {!appliedToken ? (
            <section className="panel empty-hero">
              <h2>work_server'a bağlanın</h2>
              <ol className="steps">
                <li><code>work_server</code> sürecini başlatın (adres: <code>{WORK_SERVER_URL}</code>).</li>
                <li>Bootstrap token'ını soldaki alana yapıştırın.</li>
                <li>“Bağlan”a basın — metrikler ve work listesi burada görünür.</li>
              </ol>
            </section>
          ) : (
            <>
              {metrics && (
                <section className="metrics" aria-label="Özet metrikler">
                  <button type="button" className={`metric${stateFilter === null ? " metric-active" : ""}`} onClick={() => pickState(null)}>
                    <strong>{metrics.total_works}</strong>
                    <span>Toplam work</span>
                  </button>
                  {Object.entries(metrics.by_state).map(([state, count]) => (
                    <button
                      key={state}
                      type="button"
                      className={`metric${stateFilter === state ? " metric-active" : ""}`}
                      aria-pressed={stateFilter === state}
                      onClick={() => pickState(state)}
                    >
                      <strong>{count}</strong>
                      <span>{stateMeta(state).label}</span>
                    </button>
                  ))}
                </section>
              )}

              <section className="panel" aria-labelledby="works-title">
                <div className="panel-head">
                  <h2 id="works-title" className="panel-title">
                    Works{" "}
                    <span className="count">
                      {filtered.length === works.length ? works.length : `${filtered.length} / ${works.length}`}
                    </span>
                  </h2>
                  <div className="toolbar">
                    <div className="search">
                      <label htmlFor="search" className="sr-only">Work ara</label>
                      <input
                        id="search"
                        ref={searchRef}
                        type="search"
                        value={search}
                        onChange={(e) => { setSearch(e.target.value); setPage(0); }}
                        placeholder="Başlık veya ID ara  ( / )"
                      />
                    </div>
                    <button
                      type="button"
                      className="btn ghost"
                      aria-pressed={!sortNewest}
                      onClick={() => setSortNewest((v) => !v)}
                    >
                      {sortNewest ? "En yeni önce" : "En eski önce"}
                    </button>
                  </div>
                </div>

                {truncated && (
                  <p className="hint banner-hint">
                    Toplam {totalWorks} work var; liste ilk {works.length} kaydı gösteriyor. Arama ve filtreler bu küme içinde çalışır.
                  </p>
                )}
                {stateFilter && (
                  <p className="hint banner-hint">
                    Filtre: <strong>{stateMeta(stateFilter).label}</strong>{" "}
                    <button type="button" className="link-btn" onClick={() => pickState(null)}>temizle</button>
                  </p>
                )}

                {conn === "loading" && works.length === 0 ? (
                  <div className="skeleton" aria-label="Yükleniyor">
                    {[0, 1, 2, 3].map((i) => <div key={i} className="skeleton-row" />)}
                  </div>
                ) : pageRows.length === 0 ? (
                  <div className="empty">
                    <p className="empty-title">
                      {hasFilters ? "Eşleşen work yok" : "Henüz work yok"}
                    </p>
                    <p className="hint">
                      {hasFilters
                        ? "Arama veya durum filtresini temizleyip tekrar deneyin."
                        : "Soldaki formdan ilk mesajı bırakarak yeni bir work oluşturun."}
                    </p>
                    {hasFilters ? (
                      <button type="button" className="btn" onClick={() => { setSearch(""); pickState(null); }}>
                        Filtreleri temizle
                      </button>
                    ) : (
                      <button type="button" className="btn" onClick={() => composerRef.current?.focus()}>
                        Yeni work oluştur
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="table-wrap">
                    <table className="table">
                      <thead>
                        <tr>
                          <th scope="col">Work</th>
                          <th scope="col">Durum</th>
                          <th scope="col">Oluşturulma</th>
                        </tr>
                      </thead>
                      <tbody>
                        {pageRows.map((w) => {
                          const meta = stateMeta(w.state);
                          return (
                            <tr key={w.id}>
                              <td>
                                <span className="work-title">{w.title || "(başlıksız)"}</span>
                                <span className="work-id" title={w.id}>{shortId(w.id)}</span>
                              </td>
                              <td>
                                <span className={`badge tone-${meta.tone}`} title={meta.hint}>
                                  <span className="badge-dot" aria-hidden="true" />
                                  {meta.label}
                                </span>
                              </td>
                              <td className="nowrap" title={formatAbsolute(w.created_at)}>
                                {formatRelative(w.created_at)}
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                )}

                {filtered.length > PAGE_SIZE && (
                  <nav className="pagination" aria-label="Sayfalama">
                    <button type="button" className="btn ghost" disabled={safePage === 0} onClick={() => setPage(0)}>İlk</button>
                    <button type="button" className="btn ghost" disabled={safePage === 0} onClick={() => setPage((p) => Math.max(0, p - 1))}>Önceki</button>
                    <span className="page-info" aria-current="page">
                      Sayfa {safePage + 1} / {pageCount}
                    </span>
                    <button type="button" className="btn ghost" disabled={safePage >= pageCount - 1} onClick={() => setPage((p) => Math.min(pageCount - 1, p + 1))}>Sonraki</button>
                    <button type="button" className="btn ghost" disabled={safePage >= pageCount - 1} onClick={() => setPage(pageCount - 1)}>Son</button>
                  </nav>
                )}
              </section>
            </>
          )}
        </main>
      </div>

      <footer className="footer">
        <span>Faz 1 — metrikler ve work listesi. Bulgu/token/maliyet özetleri Faz 2'de.</span>
      </footer>
    </div>
  );
}
