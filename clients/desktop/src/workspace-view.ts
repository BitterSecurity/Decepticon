import { useCallback, useState } from "react";

type WorkKey = string | null;
const initialView = {
  open: false,
  example: false,
  tool: "Browser",
  documentId: null as string | null,
  reading: false,
  reportSection: "Findings",
};

export type WorkspaceView = typeof initialView;
export type UpdateView = (patch: Partial<WorkspaceView>) => void;

// Only presentation preferences live here. Response text stays in the active
// conversation and is looked up again after each work switch.
export function useWorkspaceView(key: WorkKey) {
  const [views, setViews] = useState(() => new Map<WorkKey, WorkspaceView>());
  const update: UpdateView = useCallback((patch: Partial<WorkspaceView>) => {
    setViews(previous => new Map(previous).set(key, {
      ...(previous.get(key) ?? initialView),
      ...patch,
    }));
  }, [key]);
  return [views.get(key) ?? initialView, update] as const;
}
