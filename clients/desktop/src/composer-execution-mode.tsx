/** Manul companion-chat execution mode UI (local active, cloud disabled until SaaS). */
export function ComposerExecutionMode() {
  return <div role="group" aria-label="Decepticon execution mode" className="desktop-composer-mode">
    <span className="desktop-composer-mode-current" aria-label="Local mode active" title="Decepticon runs on this device.">
      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><rect x="4" y="5" width="16" height="12" rx="2" /><path d="M8 19h8" /></svg>
      Local
    </span>
    <button type="button" disabled aria-label="Cloud mode, available when Decepticon SaaS launches"
      title="Available when Decepticon SaaS launches.">
      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><path d="M6.5 19a4.5 4.5 0 0 1 0-9 6 6 0 0 1 11 1.8A3.5 3.5 0 0 1 17.5 19Z" /></svg>
      Cloud
    </button>
  </div>;
}