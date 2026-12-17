import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Minus, Square, X } from "lucide-react";

export function WindowCaption({ onError }: { onError: (message: string) => void }) {
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    const window = getCurrentWindow();
    let active = true;
    let unlisten: (() => void) | undefined;
    const sync = () => void window.isMaximized().then(value => {
      if (active) setMaximized(value);
    }).catch(() => onError("The window state could not be read."));
    sync();
    void window.onResized(sync).then(dispose => {
      if (active) unlisten = dispose;
      else dispose();
    }).catch(() => onError("The window state could not be tracked."));
    return () => { active = false; unlisten?.(); };
  }, [onError]);

  function run(action: "minimize" | "toggleMaximize" | "close") {
    void getCurrentWindow()[action]().catch(() => onError("The window control didn’t respond."));
  }

  return <div className="work-toolbar-glass work-window-caption" role="group" aria-label="Window controls">
    <button type="button" aria-label="Minimize" title="Minimize" onClick={() => run("minimize")}><Minus size={15} aria-hidden="true" /></button>
    <button type="button" aria-label={maximized ? "Restore" : "Maximize"} title={maximized ? "Restore" : "Maximize"} onClick={() => run("toggleMaximize")}>{maximized ? <Copy size={14} aria-hidden="true" /> : <Square size={13} aria-hidden="true" />}</button>
    <button type="button" className="work-window-close" aria-label="Close window" title="Close window" onClick={() => run("close")}><X size={16} aria-hidden="true" /></button>
  </div>;
}
