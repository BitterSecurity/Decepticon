import still from "./assets/companion/decepticon-motion/still.png";

/**
 * Welcome identity: single transparent felt skink (Manul decepticon-motion still).
 * MS Choi reference: /cursor/stores/.../media/desktop-welcome-skink.png — that file is a
 * screen capture with UI chrome baked in; runtime uses the motion still asset only.
 */
export function WelcomeSkink({ size }: { size: number }) {
  return <img
    className="companion-avatar welcome-skink"
    src={still}
    alt=""
    width={size}
    height={size}
    draggable={false}
  />;
}