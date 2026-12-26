import { useEffect, useRef, useState } from "react";

type MenuId = "file" | "edit" | "view" | "help";

export function DesktopMenubar({
  onNewEngagement,
  onSettings,
  onToggleRail,
  onToggleDetails,
  onAtmosphere,
  onBack,
  onForward,
  canGoBack,
  canGoForward,
}: {
  onNewEngagement: () => void;
  onSettings: () => void;
  onToggleRail: () => void;
  onToggleDetails: () => void;
  onAtmosphere: (value: "day" | "dusk" | "night") => void;
  onBack: () => void;
  onForward: () => void;
  canGoBack: boolean;
  canGoForward: boolean;
}) {
  const [open, setOpen] = useState<MenuId | null>(null);
  const root = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(null);
    };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") setOpen(null); };
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", escape);
    return () => {
      window.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", escape);
    };
  }, [open]);

  function choose(action: () => void) {
    setOpen(null);
    action();
  }

  return <div className="desktop-menubar" ref={root} role="menubar" aria-label="Application menu">
    {([
      ["file", "File", <>
        <button type="button" role="menuitem" onClick={() => choose(onNewEngagement)}>New engagement</button>
        <button type="button" role="menuitem" onClick={() => choose(onSettings)}>Settings</button>
      </>],
      ["edit", "Edit", <>
        <button type="button" role="menuitem" onClick={() => choose(() => document.querySelector<HTMLTextAreaElement>("textarea[aria-label='Message Decepticon']")?.focus())}>Focus composer</button>
      </>],
      ["view", "View", <>
        <button type="button" role="menuitem" disabled={!canGoBack} onClick={() => choose(onBack)}>Back</button>
        <button type="button" role="menuitem" disabled={!canGoForward} onClick={() => choose(onForward)}>Forward</button>
        <button type="button" role="menuitem" onClick={() => choose(onToggleRail)}>Toggle sidebar</button>
        <button type="button" role="menuitem" onClick={() => choose(onToggleDetails)}>Engagement details</button>
        <button type="button" role="menuitem" onClick={() => choose(() => onAtmosphere("day"))}>Day atmosphere</button>
        <button type="button" role="menuitem" onClick={() => choose(() => onAtmosphere("dusk"))}>Dusk atmosphere</button>
        <button type="button" role="menuitem" onClick={() => choose(() => onAtmosphere("night"))}>Night atmosphere</button>
      </>],
      ["help", "Help", <>
        <button type="button" role="menuitem" onClick={() => choose(onSettings)}>Local settings</button>
      </>],
    ] as const).map(([id, label, items]) => <div key={id} className="desktop-menubar-item">
      <button type="button" role="menuitem" aria-haspopup="menu" aria-expanded={open === id} onClick={() => setOpen(open === id ? null : id)}>{label}</button>
      {open === id && <div className="desktop-menubar-menu" role="menu">{items}</div>}
    </div>)}
  </div>;
}
