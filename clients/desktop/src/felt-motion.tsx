import { useEffect, useState } from "react";
import still from "./assets/companion/decepticon-motion/still.png";
import idle from "./assets/companion/decepticon-motion/idle.webp";
import listening from "./assets/companion/decepticon-motion/listening.webp";
import thinking from "./assets/companion/decepticon-motion/thinking.webp";
import working from "./assets/companion/decepticon-motion/working.webp";
import approval from "./assets/companion/decepticon-motion/approval.webp";
import done from "./assets/companion/decepticon-motion/done.webp";
import error from "./assets/companion/decepticon-motion/error.webp";
import rest from "./assets/companion/decepticon-motion/rest.webp";

const motionAssets = { idle, listening, thinking, working, approval, done, error, rest };
export type FeltMotionState = keyof typeof motionAssets;
export type FeltMotion = { state: FeltMotionState; turnId?: string };
export const idleFeltMotion: FeltMotion = { state: "idle" };

/** Manul FeltMotionPortrait logic for the Decepticon skink only. */
export function FeltMotionPortrait({ motion, active, restWhenIdle, size = 320 }: {
  motion: FeltMotion;
  active: boolean;
  restWhenIdle?: boolean;
  size?: number;
}) {
  const [allowMotion, setAllowMotion] = useState(false);
  const [settled, setSettled] = useState<string>();
  const [resting, setResting] = useState(false);
  const oneShot = motion.state === "done" || motion.state === "error" || motion.state === "approval";
  const animationKey = `${motion.state}:${motion.turnId ?? ""}`;
  useEffect(() => {
    const preference = matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => setAllowMotion(!preference.matches && !document.hidden);
    preference.addEventListener("change", update);
    document.addEventListener("visibilitychange", update);
    update();
    return () => {
      preference.removeEventListener("change", update);
      document.removeEventListener("visibilitychange", update);
    };
  }, []);
  const eligible = active && allowMotion;
  const canRest = eligible && restWhenIdle && motion.state === "idle";
  useEffect(() => {
    if (!canRest) return;
    const timer = window.setTimeout(() => setResting(true), 24_000);
    return () => {
      window.clearTimeout(timer);
      setResting(false);
    };
  }, [canRest]);
  const state = oneShot && settled === animationKey ? "idle"
    : canRest && resting ? "rest" : motion.state;
  const target = eligible ? motionAssets[state] : still;
  const [readySrc, setReadySrc] = useState(still);
  useEffect(() => {
    let current = true;
    setReadySrc(still);
    if (target === still) return;
    const candidate = new Image();
    candidate.src = target;
    candidate.decode().then(() => { if (current) setReadySrc(target); }, () => {});
    return () => { current = false; };
  }, [target, animationKey]);
  useEffect(() => {
    if (!oneShot || settled === animationKey) return;
    if (!eligible) {
      setSettled(animationKey);
      return;
    }
    const lifetime = motion.state === "approval" ? 3200 : 1800;
    const timer = setTimeout(() => setSettled(animationKey), readySrc !== target ? 5000 : lifetime);
    return () => clearTimeout(timer);
  }, [animationKey, eligible, motion.state, oneShot, readySrc, settled, target]);

  return <img
    key={animationKey}
    className="desktop-felt-motion-portrait companion-avatar"
    data-felt-character="decepticon"
    data-felt-motion={active ? state : "still"}
    src={eligible && readySrc === target ? target : still}
    alt="" draggable={false} width={size} height={size}
    style={{ width: size, height: size }}
    onError={event => {
      const img = event.currentTarget;
      if (img.getAttribute("src") !== still) img.src = still;
    }}
  />;
}