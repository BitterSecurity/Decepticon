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
  const dialog = useRef<HTMLElement>(null);

  useEffect(() => {
    firstInput.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.preventDefault(); onClose(); }
      if (event.key !== "Tab" || !dialog.current) return;
      const focusable = [...dialog.current.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled)")];
      if (!focusable.length) return;
      const first = focusable[0], last = focusable[focusable.length - 1];
      if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus(); }
      else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
      else if (!dialog.current.contains(document.activeElement)) { event.preventDefault(); first.focus(); }
    };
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

  return <div className="model-shade" role="presentation"><section ref={dialog} className="model-panel" role="dialog" aria-modal="true" aria-label="Model connection settings">
    <header><div><span className="eyebrow">LOCAL MODEL</span><h2>Connect Decepticon</h2><p>Choose the model used for your scope conversation. Use HTTPS for remote servers. Sandbox setup comes after scope review.</p></div><button type="button" onClick={onClose} aria-label="Close model settings">×</button></header>
    <div className="model-notices">
      {error && <p role="alert">{error}</p>}
      {browserPreview && <p role="status">Browser preview only. Nothing is saved here.</p>}
      {status?.restart_required && <p role="status">{saved ? "Settings saved for the next app launch. The current conversation service keeps its existing model connection until you restart Decepticon." : "The local conversation service is running. Changes saved here will apply after you restart Decepticon."}</p>}
      {saved && !status?.restart_required && <p role="status">Model settings saved. They apply when the local conversation service starts.</p>}
    </div>
    <form onSubmit={event => void submit(event)}><div className="model-fields">
      <label>Model server URL<input ref={firstInput} required type="url" maxLength={2048} value={profile.model_base_url} onChange={event => setProfile(value => ({ ...value, model_base_url: event.target.value }))} /></label>
      <label>Model ID<input required maxLength={256} value={profile.model_id} onChange={event => setProfile(value => ({ ...value, model_id: event.target.value }))} placeholder="Your model route" /></label>
      <label>API key<input type="password" autoComplete="new-password" maxLength={8192} value={key} required={!status?.key_present || status.source === "environment"} onChange={event => setKey(event.target.value)} placeholder={status?.source === "saved" && status.key_present ? "Saved locally · leave blank to keep" : "Enter API key to save on this device"} /></label>
    </div><footer className="model-footer"><p>Saved on this device. The API key is never shown again.</p><button type="submit" disabled={busy || browserPreview}>{browserPreview ? "Native app required" : busy ? "Saving…" : "Save model"}</button></footer>
    </form>
  </section></div>;
}
