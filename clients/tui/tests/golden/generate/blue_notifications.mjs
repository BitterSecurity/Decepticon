// Records the original's text for notifications that need no sanitizing.
// Copy into clients/cli after `npm run build`, then: node blue_notifications.mjs
import { formatBlueNotification, formatBlueNotificationDetails } from "./dist/hooks/useBlueNotifications.js";

const base = { id: "inc-1", severity: "high", rule_id: "sqli" };
const long = "word ".repeat(100).trim();
const notifications = [
  { kind: "detected", payload: base },
  { kind: "detected", payload: { id: "bare" } },
  { kind: "detected", payload: { ...base, evidence: { method: "GET", uri: "/a", status: 404 } } },
  { kind: "detected", payload: { ...base, evidence: { uri: "/only" } } },
  { kind: "detected", payload: { ...base, evidence: { message_excerpt: "x".repeat(150) } } },
  { kind: "assessment", payload: base },
  { kind: "assessment", payload: { ...base, analysis: "Confirmed." } },
  { kind: "assessment", payload: { ...base, analysis: long } },
  { kind: "analysis_error", payload: { ...base, error: "timeout" } },
  { kind: "watch_alert", payload: { id: "w", analysis: "Needs review.", evidence: { event_seqs: [7, 9] } } },
  { kind: "watch_alert", payload: { id: "w", severity: "medium", evidence: { event_seqs: [1, 2, 3, 4, 5, 6, 7, 8, 9] } } },
  { kind: "watch_alert", payload: { id: "w", evidence: { event_seqs: [] } } },
  { kind: "watch_error", payload: { id: "g", start_seq: 10, end_seq: 12, error: "agent unavailable" } },
  { kind: "watch_error", payload: { id: "g", start_seq: 10 } },
  { kind: "watch_error", payload: { id: "g" } },
  { kind: "coverage_gap", payload: { id: "c", reason: "collector_restarted" } },
  { kind: "coverage_gap", payload: { id: "c", reason: "receiver_state_replaced" } },
  { kind: "coverage_gap", payload: { id: "c", reason: "collector_data_loss" } },
  { kind: "coverage_gap", payload: { id: "c", reason: "collector_data_loss", counters: { dropped: 2, skipped: 1.5 } } },
  { kind: "coverage_gap", payload: { id: "c", reason: "other", counters: {} } },
  { kind: "coverage_gap", payload: { id: "c" } },
  { kind: "coverage_restored", payload: { id: "c" } },
].map((notification, index) => ({ seq: index + 1, ...notification }));
console.log(JSON.stringify(notifications.map((notification) => ({
  notification, en: formatBlueNotification(notification, "en"), ko: formatBlueNotification(notification, "ko-KR"),
  details: formatBlueNotificationDetails(notification),
})), null, 1));
