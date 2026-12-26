import { useLayoutEffect, type ReactNode, type RefObject } from "react";
import { WorkGlassUnderlay } from "./glass/underlay";

/** Manul src/desktop/chat-workspace.tsx — desktop composer shell and dock sizing. */
export function ChatComposer({ desktop, input, children, onSend }: {
  desktop: boolean;
  input: ReactNode;
  children: ReactNode;
  onSend: () => void;
}) {
  return <form onSubmit={event => { event.preventDefault(); onSend(); }}>
    <div
      data-slot="input-group"
      role="group"
      className={desktop ? "desktop-composer desktop-composer-bar" : "desktop-composer"}
    >
      {desktop && <WorkGlassUnderlay radius={24} surface="panel" />}
      {input}
      <div data-slot="input-group-addon" data-align="block-end" role="group">{children}</div>
    </div>
  </form>;
}

export function useChatDock(enabled: boolean, transcript: RefObject<HTMLDivElement | null>,
  contentRef: RefObject<HTMLDivElement | null>, dockRef: RefObject<HTMLDivElement | null>,
  pinned: RefObject<boolean>) {
  useLayoutEffect(() => {
    const view = transcript.current;
    const content = contentRef.current;
    const dock = dockRef.current;
    if (!enabled || !view || !content || !dock) return;
    const update = () => {
      view.style.setProperty("--desktop-chat-dock-height", `${dock.offsetHeight}px`);
      if (pinned.current) view.scrollTop = view.scrollHeight;
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(dock);
    observer.observe(content);
    return () => observer.disconnect();
  }, [enabled, transcript, contentRef, dockRef, pinned]);
}