import { useId } from "react";
import { Moon, Sun, Sunset } from "lucide-react";
import { WorkGlassUnderlay } from "./glass/underlay";
import type { AtmospherePhase } from "./backdrop";

const stops = [
  { phase: "day", label: "Day", Icon: Sun },
  { phase: "dusk", label: "Dusk", Icon: Sunset },
  { phase: "night", label: "Night", Icon: Moon },
] as const;

export function AtmosphereSwitch({ phase, onChange }: { phase: AtmospherePhase; onChange: (phase: AtmospherePhase) => void }) {
  const name = useId();
  return <div role="radiogroup" aria-label="Atmosphere" className="desktop-atmosphere-switch" data-phase={phase}>
    <WorkGlassUnderlay radius={17} surface="control" />
    <span className="desktop-atmosphere-switch-thumb desktop-selection-lens" aria-hidden="true">
      <WorkGlassUnderlay radius={13} surface="control" />
    </span>
    {stops.map(({ phase: stop, label, Icon }) => <label key={stop} title={label}>
      <input type="radio" name={name} aria-label={label} checked={phase === stop} onChange={() => onChange(stop)} onClick={() => { if (phase === stop) onChange(stop); }} />
      <span aria-hidden="true"><Icon size={15} /></span>
    </label>)}
  </div>;
}
