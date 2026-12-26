import { useEffect, useState, type ReactNode, type Ref } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { WorkGlassUnderlay } from "./glass/underlay";
import { IconCopyRestore, IconMinus, IconSquare, IconX } from "./toolbar-icons";

export const nativeWindows = isTauri() && navigator.userAgent.includes("Windows");
export const nativeMac = isTauri() && navigator.userAgent.includes("Mac");

export function WindowCaption({
  notificationRef,
  children,
  onError,
}: {
  notificationRef?: Ref<HTMLDivElement>;
  children?: ReactNode;
  onError: (message: string) => void;
}) {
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
    void getCurrentWindow()[action]().catch(() => onError("The window control did not respond."));
  }

  return <div className="desktop-toolbar-glass desktop-caption" role="group" aria-label="Window controls">
    <WorkGlassUnderlay radius={17} surface="control" />
    <div className="desktop-caption-notifications contents-host" ref={notificationRef}>{children}</div>
    <button type="button" aria-label="Minimize" title="Minimize" onClick={() => run("minimize")}><IconMinus /></button>
    <button type="button" aria-label={maximized ? "Restore" : "Maximize"} title={maximized ? "Restore" : "Maximize"} onClick={() => run("toggleMaximize")}>{maximized ? <IconCopyRestore /> : <IconSquare />}</button>
    <button type="button" className="desktop-caption-close" aria-label="Close window" title="Close window" onClick={() => run("close")}><IconX /></button>
  </div>;
}