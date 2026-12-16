import { LiquiGlass } from "./LiquiGlass";

/** Decorative optical layer. All readable content stays above this surface. */
export function WorkGlassUnderlay() {
  return <LiquiGlass as="span" aria-hidden="true" className="work-glass-underlay"
    radius={20} material="auto" profile="convex" frost={0.26} blur={1}
    refraction={42} bezel={10} specular={0.66} dispersion={0} />;
}
