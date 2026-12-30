import { Button } from "@base-ui/react/button";
import { ArrowDown } from "lucide-react";
import { useLayoutEffect, useState, type ReactNode, type RefObject } from "react";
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
      {desktop && <WorkGlassUnderlay radius={24} />}
      {input}
      <div data-slot="input-group-addon" data-align="block-end" role="group">{children}</div>
    </div>
  </form>;
}

export function useChatDock(enabled: boolean, transcript: RefObject<HTMLDivElement | null>,
  contentRef: RefObject<HTMLDivElement | null>, dockRef: RefObject<HTMLDivElement | null>,
  workId: string | null, example: boolean) {
  const [detached, setDetached] = useState(false);
  useLayoutEffect(() => {
    const view = transcript.current;
    const content = contentRef.current;
    const dock = dockRef.current;
    if (!enabled || !view || !content || !dock) return;
    let pinned = true;
    const measure = () => {
      const atEnd = view.scrollHeight - view.scrollTop - view.clientHeight < 8;
      if (pinned === atEnd) return;
      pinned = atEnd;
      setDetached(!pinned);
    };
    const update = () => {
      view.style.setProperty("--desktop-chat-dock-height", `${dock.offsetHeight}px`);
      if (pinned) view.scrollTop = view.scrollHeight;
      else measure();
    };
    setDetached(false);
    update();
    view.addEventListener("scroll", measure, { passive: true });
    const observer = new ResizeObserver(update);
    observer.observe(dock);
    observer.observe(content);
    observer.observe(view);
    return () => {
      observer.disconnect();
      view.removeEventListener("scroll", measure);
    };
  }, [enabled, transcript, contentRef, dockRef, workId, example]);

  return detached;
}

export function JumpToLatest({ transcript }: { transcript: RefObject<HTMLDivElement | null> }) {
  function jump() {
    const view = transcript.current;
    if (!view) return;
    view.focus({ preventScroll: true });
    view.scrollTo({
      top: view.scrollHeight,
      behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "instant" : "smooth",
    });
  }
  return <Button className="jump-latest" aria-label="Jump to latest message" title="Jump to latest message" onClick={jump}>
    <WorkGlassUnderlay radius={20} surface="control" />
    <ArrowDown size={20} aria-hidden />
  </Button>;
}
