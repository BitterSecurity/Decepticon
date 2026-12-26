import { FeltMotionPortrait, idleFeltMotion } from "./felt-motion";

/** Welcome identity uses the same Manul Decepticon skink motion stack as chat. */
/** `label` is reserved for future screen-reader copy; identity wordmark stays out of the chrome. */
export function CompanionAvatar({ size }: { size: number; label: string }) {
  return <FeltMotionPortrait motion={idleFeltMotion} active restWhenIdle size={size} />;
}