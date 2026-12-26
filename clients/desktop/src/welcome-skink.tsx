import welcomeSkink from "./assets/companion/welcome-skink.png";

/** MS Choi welcome reference — single felt skink, no carousel or alternate avatars. */
export function WelcomeSkink({ size }: { size: number }) {
  return <img
    className="companion-avatar welcome-skink"
    src={welcomeSkink}
    alt=""
    width={size}
    height={size}
    draggable={false}
  />;
}