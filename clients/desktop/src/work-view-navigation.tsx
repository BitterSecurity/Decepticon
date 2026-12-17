import { useLayoutEffect, useRef, type ReactNode } from "react";

export function WorkViewNavigation({ current, children }: { current: string | null; children: ReactNode }) {
  const navigationRef = useRef<HTMLDivElement>(null);
  const plateRef = useRef<HTMLSpanElement>(null);

  useLayoutEffect(() => {
    const navigation = navigationRef.current;
    const plate = plateRef.current;
    if (!navigation || !plate) return;

    const buttons = Array.from(navigation.querySelectorAll<HTMLButtonElement>(":scope > button"));
    let readyFrame = 0;
    const update = () => {
      const active = buttons.find(button => button.getAttribute("aria-current") === "page");
      if (!active) {
        plate.removeAttribute("data-selected");
        return;
      }

      plate.style.transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`;
      plate.style.width = `${active.offsetWidth}px`;
      plate.style.height = `${active.offsetHeight}px`;
      plate.setAttribute("data-selected", "");
      if (!plate.hasAttribute("data-ready") && !readyFrame) {
        readyFrame = requestAnimationFrame(() => plate.setAttribute("data-ready", ""));
      }
    };

    const observer = new ResizeObserver(update);
    observer.observe(navigation);
    buttons.forEach(button => observer.observe(button));
    update();
    return () => {
      cancelAnimationFrame(readyFrame);
      observer.disconnect();
    };
  }, [current]);

  return <div className="work-icon-navigation" ref={navigationRef}>
    <span className="work-icon-navigation-plate" aria-hidden="true" ref={plateRef} />
    {children}
  </div>;
}
