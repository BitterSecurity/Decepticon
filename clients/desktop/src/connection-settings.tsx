import { useState, type FormEvent } from "react";
import { saveConnection, type ConnectionProfile, type ConnectionStatus } from "./connection-api";

const empty: ConnectionProfile = {
  model_base_url: "http://127.0.0.1:4000/v1",
  forced_model: "",
  openshell_endpoint: "http://127.0.0.1:8080",
  openshell_image: "",
  browser_provider: "none",
};

export function ConnectionSettings({ status, required, previewOnly, onSaved, onClose }: {
  status: ConnectionStatus | null;
  required: boolean;
  previewOnly?: boolean;
  onSaved: (status: ConnectionStatus) => void;
  onClose: () => void;
}) {
  const [profile, setProfile] = useState<ConnectionProfile>(status?.profile ?? empty);
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState(false);
  const update = (name: keyof ConnectionProfile, value: string) =>
    setProfile(current => ({ ...current, [name]: value }));

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || previewOnly) return;
    setBusy(true);
    setError("");
    try {
      const result = await saveConnection(profile, key.trim() ? key : null);
      setKey("");
      setSaved(true);
      onSaved(result);
    } catch (cause) {
      setError(typeof cause === "string" ? cause : cause instanceof Error ? cause.message : "Could not save local settings.");
    } finally { setBusy(false); }
  }

  return <div className="connection-shade"><section className="connection-panel" aria-label="Local connections">
    <header><div><span className="work-kicker">DECEPTICON / DEVICE</span><h2>Connect your workspace</h2><p>Choose the model and local OpenShell gateway used by this desktop app.</p></div>{!required && <button type="button" aria-label="Close connection settings" onClick={onClose}>×</button>}</header>
    {previewOnly && <p className="connection-notice" role="status">Browser preview only. No settings or API key will be saved.</p>}
    {status?.restart_required && <p className="connection-notice" role="status">A work service is already open. Saved changes will apply after you close and reopen Decepticon. Active work keeps its current settings.</p>}
    {saved && !status?.restart_required && <p className="connection-notice" role="status">Settings saved. You can continue to your works.</p>}
    {error && <p className="connection-error" role="alert">{error}</p>}
    <form onSubmit={event => void submit(event)}>
      <fieldset disabled={busy}><legend>Model</legend>
        <label>Model server URL<input type="url" required maxLength={2048} value={profile.model_base_url} onChange={event => update("model_base_url", event.target.value)} placeholder="http://127.0.0.1:4000/v1" /></label>
        <label>Model ID<input required maxLength={256} value={profile.forced_model} onChange={event => update("forced_model", event.target.value)} placeholder="Your model route" /></label>
        <label>API key<input type="password" autoComplete="new-password" maxLength={8192} required={!status?.key_present || status.source === "environment"} value={key} onChange={event => setKey(event.target.value)} placeholder={status?.key_present && status.source === "saved" ? "Saved locally · leave blank to keep" : "Enter your model API key"} /></label>
      </fieldset>
      <fieldset disabled={busy}><legend>Isolated sandbox</legend>
        <label>OpenShell gateway URL<input type="url" required maxLength={2048} value={profile.openshell_endpoint} onChange={event => update("openshell_endpoint", event.target.value)} placeholder="http://127.0.0.1:8080" /></label>
        <label>Pinned sandbox image<input required value={profile.openshell_image} onChange={event => update("openshell_image", event.target.value)} placeholder="registry/image@sha256:…" /></label>
        <label>Browser tools<select value={profile.browser_provider} onChange={event => update("browser_provider", event.target.value)}><option value="none">Off</option><option value="obscura">Obscura</option></select></label>
      </fieldset>
      <footer><span>{previewOnly ? "Layout preview only" : "Saved on this device. The API key is never shown again."}</span><button type="submit" disabled={busy || previewOnly}>{previewOnly ? "Native app required" : busy ? "Saving…" : "Save connections"}</button></footer>
    </form>
  </section></div>;
}
