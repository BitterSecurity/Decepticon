/** Manul companion-chat model row control; OSS opens native model settings. */
export function ComposerModelPicker({
  disabled,
  configured,
  onOpenSettings,
}: {
  disabled?: boolean;
  configured: boolean | null;
  onOpenSettings: () => void;
}) {
  const label = configured === false ? "Connect model" : "Model";
  return (
    <button
      type="button"
      className="desktop-composer-model"
      disabled={disabled}
      aria-label={`Choose model: ${label}`}
      title={configured === false ? "Model setup lives in Settings on this device." : "Open model settings"}
      onClick={onOpenSettings}
    >
      <span className="desktop-composer-model-label">{label}</span>
      <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
        <path d="M6 9l6 6 6-6" />
      </svg>
    </button>
  );
}