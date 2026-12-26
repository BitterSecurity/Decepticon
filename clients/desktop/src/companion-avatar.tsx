import { WelcomeSkink } from "./welcome-skink";

/** Desktop identity uses only the MS Choi felt still (`decepticon-motion/still.png`). */
export function CompanionAvatar({ size }: { size: number; label: string }) {
  return <WelcomeSkink size={size} />;
}