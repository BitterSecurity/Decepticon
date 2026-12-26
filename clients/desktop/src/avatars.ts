import { getExample, validateAvatar, type AvatarDefinition } from "open-bot-avatar";
import roster from "../../../runtime/quantum-agent/role_roster.json";

const gallery = import.meta.glob<{ default: unknown }>("./assets/avatars/*.json", { eager: true });
const definitions = new Map<string, AvatarDefinition>();
for (const entry of Object.values(gallery)) {
  const result = validateAvatar(entry.default);
  if (!result.ok) throw new Error("Invalid bundled agent avatar definition.");
  definitions.set(result.value.id, result.value);
}

const shapes: Record<string, string> = {
  recon: "magnifier", exploit: "rocket", finding_verifier: "shield", finding_reporter: "book",
  analyst: "brain", reverser: "camera", contract_auditor: "mug", cloud_hunter: "cloud",
  ad_operator: "bull", postexploit: "ghost", phisher: "witch-hat", mobile_operator: "bunny",
  wireless_operator: "star", osint_operator: "cat", iot_operator: "egg", ics_operator: "paint-brush",
  forensicator: "palette", supply_chain_operator: "lightbulb",
};
const palette = ["#ec8867", "#d79b75", "#9ab9cd", "#c3a5cd", "#9dbdb6", "#d3ab76"];

export const coordinator = getExample("chat")!;
export const companion = definitions.get("cat") ?? getExample("cat")!;
export const agents = roster.specs
  .filter(spec => spec.parent_agents.includes("decepticon") && (spec.bundle == null || spec.bundle === "standard"))
  .sort((left, right) => left.priority - right.priority || left.name.localeCompare(right.name))
  .map((spec, index) => {
    const definition = definitions.get(shapes[spec.name]) ?? getExample(shapes[spec.name]);
    if (!definition) throw new Error(`No avatar definition for ${spec.name}`);
    const color = palette[index % palette.length];
    return { id: spec.name, label: spec.name.replaceAll("_", " "), description: spec.description, definition, color };
  });
