import { LiquiGlass } from "./LiquiGlass";

/** Decorative optical layer. All readable content stays above this surface. */
export function WorkGlassUnderlay({
  radius = 20,
  surface = "panel",
}: {
  radius?: number;
  surface?: "panel" | "control";
}) {
  const compact = surface === "control";
  return <LiquiGlass as="span" aria-hidden="true" className="work-glass-underlay"
    radius={radius} material="auto" profile="convex"
    frost={compact ? 0.12 : 0.2} blur={1}
    refraction={compact ? 36 : 60} bezel={compact ? 9 : 12}
    specular={0.7} dispersion={0} />;
}