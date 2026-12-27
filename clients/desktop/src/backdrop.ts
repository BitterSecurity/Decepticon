import { useEffect, useState } from "react";

export type AtmospherePhase = "day" | "dusk" | "night";
export type HabitatAtmosphere = AtmospherePhase | "local-time";

const preference = "decepticon-desktop-atmosphere-v1";

function isPhase(value: unknown): value is AtmospherePhase {
  return value === "day" || value === "dusk" || value === "night";
}

export function loadHabitatAtmosphere(): HabitatAtmosphere {
  try {
    const saved = localStorage.getItem(preference);
    if (saved === "local-time" || isPhase(saved)) return saved;
  } catch { return "local-time"; }
  return "local-time";
}

export function saveHabitatAtmosphere(value: HabitatAtmosphere) {
  try { localStorage.setItem(preference, value); } catch { /* Keep the session choice. */ }
}

const dayStarts = 6 * 60;
const duskStarts = 17 * 60 + 30;
const nightStarts = 19 * 60 + 30;

function phaseAt(date: Date): AtmospherePhase {
  const minute = date.getHours() * 60 + date.getMinutes();
  if (minute < dayStarts || minute >= nightStarts) return "night";
  return minute >= duskStarts ? "dusk" : "day";
}

export function useHabitatPhase(atmosphere: HabitatAtmosphere): AtmospherePhase {
  const [phase, setPhase] = useState(() => phaseAt(new Date()));
  useEffect(() => {
    if (atmosphere !== "local-time") return;
    const sync = () => setPhase(phaseAt(new Date()));
    sync();
    const timer = window.setInterval(sync, 15_000);
    window.addEventListener("focus", sync);
    document.addEventListener("visibilitychange", sync);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", sync);
      document.removeEventListener("visibilitychange", sync);
    };
  }, [atmosphere]);
  return atmosphere === "local-time" ? phase : atmosphere;
}
