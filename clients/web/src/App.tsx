import { useCallback, useEffect, useState } from "react";
import {
  createWork,
  getMetrics,
  getToken,
  listWorks,
  setToken,
  type MetricsView,
  type WorkView,
} from "./api";

const STATE_LABELS: Record<string, string> = {
  provisioning: "Hazırlanıyor",
  interviewing: "Görüşme",
  approval_pending: "Onay bekleniyor",
  approved: "Onaylandı",
  needs_attention: "Dikkat gerekiyor",
};

export default function App() {
  const [token, setTokenState] = useState(getToken());
  const [metrics, setMetrics] = useState<MetricsView | null>(null);
  const [works, setWorks] = useState<WorkView[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    if (!token) return;
    try {
      setMetrics(await getMetrics());
      setWorks(await listWorks());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Bağlantı hatası");
    }
  }, [token]);

  useEffect(() => {
    void refresh();
    const id = setInterval(() => void refresh(), 5000);
    return () => clearInterval(id);
  }, [refresh]);

  const saveToken = (value: string) => {
    setToken(value);
    setTokenState(value);
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!draft.trim() || busy) return;
    setBusy(true);
    try {
      await createWork(draft.trim());
      setDraft("");
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Oluşturulamadı");
    } finally {
      setBusy(false);
    }
  };

  return (
    <main>
      <header>
        <h1>Decepticon Web</h1>
        <p>work_server metrikleri — Faz 1 (read-only + yeni work)</p>
      </header>

      <section className="card">
        <label>
          work_server adresi:{" "}
          <code>{import.meta.env.VITE_WORK_SERVER_URL ?? "http://127.0.0.1:8420"}</code>
        </label>
        <label>
          Auth token (x-decepticon-work-auth)
          <input
            type="password"
            value={token}
            onChange={(e) => saveToken(e.target.value)}
            placeholder="work_server bootstrap token"
          />
        </label>
        <button onClick={() => void refresh()}>Yenile</button>
        {error && <p className="error">{error}</p>}
      </section>

      {metrics && (
        <section className="cards">
          <div className="card stat">
            <strong>{metrics.total_works}</strong>
            <span>Toplam work</span>
          </div>
          {Object.entries(metrics.by_state).map(([state, count]) => (
            <div className="card stat" key={state}>
              <strong>{count}</strong>
              <span>{STATE_LABELS[state] ?? state}</span>
            </div>
          ))}
        </section>
      )}

      <section className="card">
        <h2>Yeni work</h2>
        <form onSubmit={submit}>
          <input
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            placeholder="İlk mesaj: hedef, kapsam, hariç tutulanlar…"
          />
          <button disabled={busy || !token}>{busy ? "Oluşturuluyor…" : "Oluştur"}</button>
        </form>
      </section>

      <section className="card">
        <h2>Works ({works.length})</h2>
        {works.length === 0 && <p>Henüz work yok veya token girilmedi.</p>}
        <ul>
          {works.map((w) => (
            <li key={w.id}>
              <strong>{w.title}</strong> — {STATE_LABELS[w.state] ?? w.state}{" "}
              <small>{w.created_at}</small>
            </li>
          ))}
        </ul>
      </section>
    </main>
  );
}
