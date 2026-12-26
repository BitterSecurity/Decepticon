import type { ReactNode } from "react";
import { WorkGlassUnderlay } from "./glass/underlay";

/** Routes supply content only; this mounted shell owns the desktop material. */
export function WorkspaceSurface({ panel, children }: {
  panel: boolean;
  children: ReactNode;
}) {
  return <div className="desktop-workspace" data-panel={panel}>
    <WorkGlassUnderlay radius={28} surface="panel" />
    {children}
  </div>;
}
