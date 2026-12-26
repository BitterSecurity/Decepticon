import still from "./assets/companion/decepticon-motion/still.png";

/**
 * Welcome-only felt skink (MS Choi asset). Never motion sprites, carousel, or open-bot-avatar on this screen.
 * Packaged file: `decepticon-motion/still.png` (verified in `scripts/verify-welcome-still.mjs`).
 */
export function WelcomeSkink({ size }: { size: number }) {
  return <img
    className="desktop-felt-motion-portrait"
    data-felt-character="decepticon"
    data-felt-motion="still"
    data-welcome-skink=""
    src={still}
    alt=""
    width={size}
    height={size}
    draggable={false}
  />;
}