"use client";

import { createContext, useCallback, useContext, useMemo, useSyncExternalStore } from "react";
import type { ReactNode } from "react";

type GlassPolicy = Readonly<{ solid: boolean; lens: boolean; reduced: boolean }>;
const Policy = createContext<GlassPolicy>({ solid: false, lens: true, reduced: false });
const serverPreference = () => false;
const mediaSubscriptions = new Map<string, { media: MediaQueryList; listeners: Set<() => void>; changed: () => void }>();


function useMediaPreference(query: string): boolean {
  const subscribe = useCallback((notify: () => void) => {
    if (typeof window.matchMedia !== "function") return () => {};
    let entry = mediaSubscriptions.get(query);
    if (!entry) {
      const media = window.matchMedia(query);
      const listeners = new Set<() => void>();
      const changed = () => { for (const listener of listeners) listener(); };
      entry = { media, listeners, changed };
      mediaSubscriptions.set(query, entry);
      media.addEventListener("change", changed);
    }
    entry.listeners.add(notify);
    const active = entry;
    return () => {
      active.listeners.delete(notify);
      if (active.listeners.size === 0) {
        active.media.removeEventListener("change", active.changed);
        mediaSubscriptions.delete(query);
      }
    };
  }, [query]);
  const snapshot = useCallback(() => typeof window.matchMedia === "function" && (mediaSubscriptions.get(query)?.media ?? window.matchMedia(query)).matches, [query]);
  return useSyncExternalStore(subscribe, snapshot, serverPreference);
}

export function GlassPolicyProvider({ children, solid = false, lens = true, reduced = false }: Readonly<{
  children: ReactNode;
  solid?: boolean;
  lens?: boolean;
  reduced?: boolean;
}>) {
  const value = useMemo(() => ({ solid, lens, reduced }), [solid, lens, reduced]);
  return <Policy value={value}>{children}</Policy>;
}

export function useGlassPolicy(): GlassPolicy {
  const policy = useContext(Policy);
  const reduced = useMediaPreference("(prefers-reduced-motion: reduce)");
  const solid = useMediaPreference("(prefers-reduced-transparency: reduce), (prefers-contrast: more), (forced-colors: active)");
  return { solid: policy.solid || solid, lens: policy.lens, reduced: policy.reduced || reduced };
}
