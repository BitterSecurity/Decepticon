import { blueBookmarkScope, blueIncidentId, readBlueBookmarks, setBlueBookmark } from "../utils/blueBookmarks.js";
import { blueDisplayText } from "../utils/blueText.js";
import { formatBlueNotificationDetails, type BlueNotification, type BlueReviewState } from "../hooks/useBlueNotifications.js";
import { formatBlueSensorState, type BlueSensorState } from "./blue.js";
import type { ChoicePickerRequest } from "./types.js";

const DETAIL_LIMIT = 8;

interface TimelineGroup {
  readonly id: string;
  readonly type: "incident" | "coverage" | "watch";
  readonly entries: BlueNotification[];
  latest: number;
  severity?: string;
  rule?: string;
}

export function groupBlueTimeline(notifications: readonly BlueNotification[]): TimelineGroup[] {
  const groups = new Map<string, TimelineGroup>();
  for (const notice of [...notifications].sort((a, b) => a.seq - b.seq)) {
    const { id, severity, rule_id } = notice.payload;
    const type = notice.kind === "coverage_gap" || notice.kind === "coverage_restored" ? "coverage"
      : notice.kind === "watch_error" ? "watch" : "incident";
    const key = `${type}:${id}`;
    let group = groups.get(key);
    if (!group) {
      group = { id, type, entries: [], latest: notice.seq };
      groups.set(key, group);
    }
    group.entries.push(notice);
    group.latest = notice.seq;
    if (severity) group.severity = severity;
    if (rule_id) group.rule = rule_id;
  }
  return [...groups.values()].sort((a, b) => b.latest - a.latest);
}

function groupLabel(group: TimelineGroup): string {
  const latestKind = group.entries.at(-1)?.kind.replaceAll("_", " ");
  if (group.type === "coverage") return `Coverage · ${latestKind}`;
  if (group.type === "watch") return "Watch · AI watch failed";
  return `${(group.severity || "incident").toUpperCase()} · ${group.rule || latestKind}`;
}

interface InboxView {
  readonly blue: BlueReviewState;
  readonly sensor?: BlueSensorState;
  readonly addSystemEvent: (message: string) => void;
  readonly openPicker: (picker: ChoicePickerRequest) => void;
}

export function reviewBlueInbox(command: string, { blue, sensor, addSystemEvent, openPicker }: InboxView): void {
  const action = command.trim().split(/\s+/, 1)[0];
  const id = command.trim().slice(action.length).trim();
  const mutation = action === "bookmark" || action === "unbookmark";
  if ((mutation && !blueIncidentId.safeParse(id).success) || (action === "bookmarks" && id) ||
      (!mutation && action !== "inbox" && action !== "bookmarks")) {
    addSystemEvent("Usage: /blue inbox [incident-id] | /blue bookmarks | /blue bookmark <incident-id> | /blue unbookmark <incident-id>");
    return;
  }
  const allGroups = groupBlueTimeline(blue.notifications);
  const scope = blueBookmarkScope();
  if (mutation) {
    if (!scope) throw new Error("Select an engagement before changing Blue bookmarks.");
    if (action === "bookmark" && !allGroups.some((group) => group.type === "incident" && group.id === id)) {
      throw new Error("Only an incident in the retained Blue timeline can be bookmarked.");
    }
    setBlueBookmark(scope, id, action === "bookmark");
    addSystemEvent(`Blue bookmark ${action === "bookmark" ? "saved" : "removed"}: ${id}.`);
    return;
  }

  let bookmarks: ReadonlySet<string> | undefined;
  if (scope) {
    try { bookmarks = readBlueBookmarks(scope); }
    catch (error) { addSystemEvent(error instanceof Error ? error.message : "Cannot read Blue bookmarks."); }
  }
  const show = (incident: string, group?: TimelineGroup) => {
    const saved = group?.type !== "coverage" && group?.type !== "watch" && bookmarks?.has(incident);
    const title = `${saved ? "★ " : ""}${group ? `${groupLabel(group)} · ` : ""}${blueDisplayText(incident, 128)}`;
    if (!group) {
      addSystemEvent(`${title}\nNo retained timeline details for this ID. /blue incidents lists incidents stored by the monitor.${saved ? `\n/blue unbookmark ${incident}` : ""}`);
      return;
    }
    const hidden = Math.max(0, group.entries.length - DETAIL_LIMIT);
    addSystemEvent([
      title,
      hidden ? `Showing the latest ${DETAIL_LIMIT} of ${group.entries.length} retained updates.` : "",
      ...group.entries.slice(-DETAIL_LIMIT).map(formatBlueNotificationDetails),
      group.type === "incident" && bookmarks && blueIncidentId.safeParse(incident).success
        ? `/blue ${saved ? "unbookmark" : "bookmark"} ${incident}` : "",
    ].filter(Boolean).join("\n\n"));
  };

  if (action === "bookmarks") {
    if (!scope) { addSystemEvent("Select an engagement to see Blue bookmarks."); return; }
    if (!bookmarks) return;
    if (!bookmarks.size) { addSystemEvent("No Blue bookmarks for this engagement. Use /blue bookmark <incident-id>."); return; }
    const incidents = new Map(allGroups.filter(({ type }) => type === "incident").map((group) => [group.id, group]));
    openPicker({ title: "Blue bookmarks · select to review",
      options: [...bookmarks].reverse().map((value) => {
        const group = incidents.get(value);
        return { value, label: `★ ${group ? groupLabel(group) : "Incident"}`,
          description: group ? `${value} · latest #${group.latest}` : `${value} · timeline not retained` };
      }), onSelect: (value) => show(value, incidents.get(value)) });
    return;
  }

  const status = [`Blue monitor: ${blue.status}`, sensor ? formatBlueSensorState(sensor) : "Sensor: unknown · Collector: unknown"];
  if (blue.collectorStatus === "gap") status.push("Observation gap reported");
  const uncertain = blue.status !== "connected" || sensor?.collector !== "ready" || blue.collectorStatus === "gap";
  addSystemEvent(status.join(" · ") + (uncertain ? "\nCoverage may be incomplete; no updates does not mean no incidents." : ""));
  if (id) { show(id, allGroups.find((group) => group.id === id && group.type === "incident") ?? allGroups.find((group) => group.id === id)); return; }
  if (!allGroups.length) {
    const empty = blue.status === "connected" ? "No Blue updates in the retained timeline."
      : blue.status === "unknown" ? "No retained Blue updates; the monitor status is not known yet."
      : "No retained Blue updates; the monitor cannot be reached.";
    addSystemEvent(empty);
    return;
  }
  blue.acknowledge();
  openPicker({ title: "Blue incident inbox · newest activity first",
    options: allGroups.map((group, index) => ({ value: String(index),
      label: `${group.type === "incident" && bookmarks?.has(group.id) ? "★ " : ""}${groupLabel(group)}`,
      description: `${blueDisplayText(group.id, 48)} · latest #${group.latest} · ${group.entries.length} update${group.entries.length === 1 ? "" : "s"}` })),
    onSelect: (value) => { const group = allGroups[Number(value)]; if (group) show(group.id, group); },
  });
}
