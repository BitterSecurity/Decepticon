import { FeltMotionPortrait, idleFeltMotion } from "./felt-motion";

/** Welcome identity uses the same Manul Decepticon skink motion stack as chat. */
export function CompanionAvatar({ size, label }: { size: number; label: string }) {
  return <FeltMotionPortrait motion={idleFeltMotion} active restWhenIdle />;
}