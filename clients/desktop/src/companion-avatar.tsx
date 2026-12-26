import { useEffect, useState } from "react";
import idle from "./assets/companion/manul/idle.webp";
import rest from "./assets/companion/manul/rest.webp";
import still from "./assets/companion/manul/still.png";

export function CompanionAvatar({ size, label }: { size: number; label: string }) {
  const [closed, setClosed] = useState(false);
  const [reducedMotion, setReducedMotion] = useState(false);
  useEffect(() => {
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    setReducedMotion(reduced.matches);
    const update = () => setReducedMotion(reduced.matches);
    reduced.addEventListener("change", update);
    if (reduced.matches) return () => reduced.removeEventListener("change", update);
    let timer = 0;
    const schedule = () => {
      timer = window.setTimeout(() => {
        setClosed(true);
        window.setTimeout(() => setClosed(false), 160);
        schedule();
      }, 2600 + Math.random() * 3200);
    };
    schedule();
    return () => {
      window.clearTimeout(timer);
      reduced.removeEventListener("change", update);
    };
  }, []);
  const src = reducedMotion ? still : closed ? rest : idle;
  return <img className="companion-avatar" src={src} width={size} height={size} alt={label} draggable={false} />;
}