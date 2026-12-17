import { useEffect, useRef, useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { browserPreview } from "./work-api";

type ModelProfile = { model_base_url: string; model_id: string };
type ModelStatus = { profile: ModelProfile | null; key_present: boolean; source: "saved" | "environment"; restart_required: boolean };
const empty: ModelProfile = { model_base_url: "http://127.0.0.1:4000/v1", model_id: "" };

export function ModelSettings({ onClose }: { onClose: () => void }) {
  const [profile, setProfile] = useState<ModelProfile>(empty);
  const [key, setKey] = useState("");
  const [status, setStatus] = useState<ModelStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState(false);
  const firstInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    firstInput.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    if (browserPreview) return;
    let alive = true;
    void invoke<ModelStatus>("model_status").then(result => {
      if (!alive) return;
      setStatus(result);
      if (result.profile) setProfile(result.profile);
    }).catch(cause => { if (alive) setError(String(cause)); });
    return () => { alive = false; };
  }, []);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || browserPreview) return;
    setBusy(true); setError("");
    try {
      const result = await invoke<ModelStatus>("model_save", { input: { profile, api_key: key || null } });
      setStatus(result); setKey(""); setSaved(true);
    } catch (cause) { setError(String(cause)); }
    finally { setBusy(false); }
  }

  return <div className="model-shade" role="presentation"><section className="model-panel" role="dialog" aria-modal="true" aria-label="Model connection settings">
    <header><div><span className="eyebrow">LOCAL MODEL</span><h2>Connect Decepticon</h2><p>Choose the model used for your scope conversation. Sandbox setup comes after scope review.</p></div><button type="button" onClick={onClose} aria-label="Close model settings">×</button></header>
    {browserPreview && <p role="status">Browser preview only. Nothing is saved here.</p>}
    {status?.restart_required && <p role="status">Settings saved for the next app launch. The current conversation service keeps its existing model connection until you restart Decepticon.</p>}
    {saved && !status?.restart_required && <p role="status">Model settings saved. They apply when the local conversation service starts.</p>}
    {error && <p role="alert">{error}</p>}
    <form onSubmit={event => void submit(event)}><label>Model server URL<input ref={firstInput} required type="url" maxLength={2048} value={profile.model_base_url} onChange={event => setProfile(value => ({ ...value, model_base_url: event.target.value }))} /></label>
      <label>Model ID<input required maxLength={256} value={profile.model_id} onChange={event => setProfile(value => ({ ...value, model_id: event.target.value }))} placeholder="Your model route" /></label>
      <label>API key<input type="password" autoComplete="new-password" maxLength={8192} value={key} required={!status?.key_present || status.source === "environment"} onChange={event => setKey(event.target.value)} placeholder={status?.source === "saved" && status.key_present ? "Saved locally · leave blank to keep" : "Enter API key to save on this device"} /></label>
      <p>Saved on this device. The API key is never shown again.</p><button type="submit" disabled={busy || browserPreview}>{browserPreview ? "Native app required" : busy ? "Saving…" : "Save model"}</button>
    </form>
  </section></div>;
}
