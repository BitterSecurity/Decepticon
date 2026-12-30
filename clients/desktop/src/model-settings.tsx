import { Input } from "@base-ui/react/input";
import { useEffect, useState, type FormEvent } from "react";
import { browserPreview, modelSettings, saveModel, type ModelSettings } from "./work-api";
import "./model-settings.css";

const servers = [
  ["http://127.0.0.1:1234/v1", "LM Studio"],
  ["http://127.0.0.1:11434/v1", "Ollama"],
  ["https://api.openai.com/v1", "OpenAI"],
  ["https://openrouter.ai/api/v1", "OpenRouter"],
];

export function ModelSettingsForm({ onSaved }: { onSaved: () => void }) {
  const [saved, setSaved] = useState<ModelSettings | null>(null);
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [connected, setConnected] = useState(false);

  useEffect(() => {
    let alive = true;
    void modelSettings().then(settings => {
      if (!alive || !settings) return;
      setSaved(settings);
      setBaseUrl(settings.base_url);
      setModel(settings.model);
    }).catch(cause => { if (alive) setError(String(cause)); });
    return () => { alive = false; };
  }, []);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError("");
    setConnected(false);
    try {
      const settings = await saveModel(baseUrl, model, key);
      setSaved(settings);
      setBaseUrl(settings.base_url);
      setModel(settings.model);
      setKey("");
      setConnected(true);
      onSaved();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  }

  const keepsKey = saved?.has_key && saved.base_url === baseUrl;
  return <form className="model-settings" onSubmit={event => void submit(event)} aria-labelledby="model-settings-title">
    <div>
      <h2 id="model-settings-title">Model connection</h2>
      <p>Choose the model that answers your scoping chat. Any OpenAI-compatible server works. Messages you send go to this server.</p>
    </div>
    <label>Server URL
      <Input required maxLength={2048} list="model-servers" spellCheck={false} placeholder="http://127.0.0.1:1234/v1"
        disabled={busy} value={baseUrl} onValueChange={setBaseUrl} />
    </label>
    <datalist id="model-servers">{servers.map(([url, name]) => <option key={url} value={url}>{name}</option>)}</datalist>
    <label>Model ID
      <Input required maxLength={256} spellCheck={false} placeholder="As listed by the server"
        disabled={busy} value={model} onValueChange={setModel} />
    </label>
    <label>API key
      <Input type="password" autoComplete="off" maxLength={8192} disabled={busy} value={key} onValueChange={setKey}
        placeholder={keepsKey ? "Saved. Leave blank to keep it" : "Optional for a server on this device"} />
    </label>
    <div className="model-settings-action">
      <button type="submit" disabled={busy || browserPreview}>{busy ? "Testing…" : "Test and save"}</button>
      <p>Sends one short request. Messages that failed are then sent again.</p>
    </div>
    {browserPreview && <p>Browser preview cannot save model settings. Open the native app.</p>}
    {error && <p role="alert" className="desktop-error">{error}</p>}
    <p role="status">{connected && "Connected. The model answered and the settings are saved on this device."}</p>
  </form>;
}
