import { useId } from "react";

type AtmospherePhase = "day" | "dusk" | "night";

const stops: { phase: AtmospherePhase; label: string; glyph: string }[] = [
  { phase: "day", label: "Day", glyph: "☀" },
  { phase: "dusk", label: "Dusk", glyph: "☁" },
  { phase: "night", label: "Night", glyph: "☾" },
];

/** MS Choi capture set: rail theme control uses CSS rim only, not LiquiGlass. */
export function AtmosphereSwitch({
  phase,
  onChange,
}: {
  phase: AtmospherePhase;
  onChange: (phase: AtmospherePhase) => void;
}) {
  const name = useId();
  return <div role="radiogroup" aria-label="Atmosphere" className="desktop-atmosphere-switch" data-phase={phase}>
    <span className="desktop-atmosphere-switch-thumb desktop-selection-lens" aria-hidden="true" />
    {stops.map(({ phase: stop, label, glyph }) => <label key={stop} title={label}>
      <input type="radio" name={name} aria-label={label} checked={phase === stop} onChange={() => onChange(stop)} />
      <span aria-hidden="true">{glyph}</span>
    </label>)}
  </div>;
}