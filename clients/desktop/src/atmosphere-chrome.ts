import { useEffect, useLayoutEffect } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { nativeMac } from "./window-caption";

export type HabitatAtmosphere = "day" | "dusk" | "night";

/** Manul: appearance is dark only in the night habitat phase (dusk stays light chrome). */
export function atmosphereAppearance(phase: HabitatAtmosphere): "light" | "dark" {
  return phase === "night" ? "dark" : "light";
}

export function useAtmosphereChrome(atmosphere: HabitatAtmosphere) {
  const appearance = atmosphereAppearance(atmosphere);
  const dark = appearance === "dark";

  useLayoutEffect(() => {
    const el = document.documentElement;
    el.classList.toggle("dark", dark);
    el.classList.toggle("light", !dark);
    el.style.colorScheme = appearance;
    el.dataset.nativeMac = nativeMac ? "true" : "false";
    el.dataset.habitatPhase = atmosphere;
  }, [appearance, atmosphere, dark]);

  useEffect(() => {
    if (!isTauri()) return;
    void getCurrentWindow()
      .setTheme(dark ? "dark" : "light")
      .catch(() => { /* native chrome is best-effort in browser preview */ });
  }, [dark]);
}