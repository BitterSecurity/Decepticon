import { useEffect, useState } from "react";
import blink from "./assets/companion/companion-blink.webp";
import open from "./assets/companion/companion-open.webp";

export function CompanionAvatar({ size, label }: { size: number; label: string }) {
  const [closed, setClosed] = useState(false);
  useEffect(() => {
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    if (reduced.matches) return;
    let timer = 0;
    const schedule = () => {
      timer = window.setTimeout(() => {
        setClosed(true);
        window.setTimeout(() => setClosed(false), 140);
        schedule();
      }, 2400 + Math.random() * 2800);
    };
    schedule();
    return () => window.clearTimeout(timer);
  }, []);
  return <img className="companion-avatar" src={closed ? blink : open} width={size} height={size} alt={label} draggable={false} />;
}
