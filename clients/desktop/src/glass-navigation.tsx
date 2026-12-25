import { useLayoutEffect, useRef, type ReactNode } from "react";

type GlassNavigationProps = {
  children: ReactNode;
  className: string;
  current: string;
  id?: string;
  label?: string;
};

/** The selected button owns the state; a single decorative plate follows it. */
export function GlassNavigation({ children, className, current, id, label }: GlassNavigationProps) {
  const plate = useRef<HTMLSpanElement>(null);
  const previous = useRef<HTMLButtonElement | null>(null);
  const animation = useRef<Animation | null>(null);

  useLayoutEffect(() => {
    const lens = plate.current;
    const group = lens?.parentElement;
    if (!lens || !group) return;
    const destination = group.querySelector<HTMLButtonElement>(':scope > button[aria-current="page"]');
    const source = previous.current;
    previous.current = destination;
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce), (forced-colors: active)");
    const stopMotion = () => animation.current?.cancel();
    const position = () => {
      if (!destination) return;
      lens.style.left = `${destination.offsetLeft}px`;
      lens.style.top = `${destination.offsetTop}px`;
      lens.style.width = `${destination.offsetWidth}px`;
      lens.style.height = `${destination.offsetHeight}px`;
    };
    const oldBounds = lens.getBoundingClientRect();
    const oldOpacity = Number(getComputedStyle(lens).opacity);
    stopMotion();
    position();
    lens.toggleAttribute("data-selected", Boolean(destination));

    if (!reduced.matches && source !== destination) {
      const bounds = lens.getBoundingClientRect();
      const adjacent = Boolean(source && destination &&
        (source.nextElementSibling === destination || destination.nextElementSibling === source));
      const sameLine = Boolean(source && destination &&
        (source.offsetTop === destination.offsetTop || source.offsetLeft === destination.offsetLeft));
      if (adjacent && sameLine) {
        animation.current = lens.animate(
          [
            { transform: `translate(${oldBounds.left - bounds.left}px, ${oldBounds.top - bounds.top}px)`,
              width: `${oldBounds.width}px`, height: `${oldBounds.height}px` },
            { transform: "translate(0, 0)", width: `${bounds.width}px`, height: `${bounds.height}px` },
          ],
          { duration: 210, easing: "cubic-bezier(.2,.75,.25,1)" },
        );
      } else if (source || (destination && oldOpacity < 1)) {
        animation.current = lens.animate(
          [{ opacity: source && destination ? .18 : oldOpacity }, { opacity: destination ? 1 : 0 }],
          { duration: 160, easing: "ease-out" },
        );
      }
    }

    const resize = new ResizeObserver(position);
    resize.observe(group);
    for (const item of group.querySelectorAll(":scope > button")) resize.observe(item);
    reduced.addEventListener("change", stopMotion);
    return () => {
      resize.disconnect();
      reduced.removeEventListener("change", stopMotion);
    };
  }, [current]);

  const Container = label ? "nav" : "div";
  return <Container id={id} aria-label={label} className={`${className} glass-navigation`}>
    <span className="glass-navigation-plate" aria-hidden="true" ref={plate} />
    {children}
  </Container>;
}
