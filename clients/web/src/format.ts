/** Single source for work-state display. Keys mirror WorkState::as_str in
 *  work_store.rs; unknown server states fall back instead of leaking raw. */
export interface StateMeta {
  label: string;
  hint: string;
  /** CSS modifier for the badge dot/ring. */
  tone: "progress" | "active" | "pending" | "done" | "alert" | "neutral";
}

export const STATE_META: Record<string, StateMeta> = {
  provisioning: { label: "Hazırlanıyor", hint: "Çalışma alanı kuruluyor", tone: "progress" },
  interviewing: { label: "Görüşme", hint: "Kapsam görüşmesi sürüyor", tone: "active" },
  approval_pending: { label: "Onay bekleniyor", hint: "RoE onayı bekleniyor", tone: "pending" },
  approved: { label: "Onaylandı", hint: "Kapsam onaylandı", tone: "done" },
  needs_attention: { label: "Dikkat gerekiyor", hint: "Operatör müdahalesi gerekli", tone: "alert" },
};

export function stateMeta(state: string): StateMeta {
  return (
    STATE_META[state] ?? {
      label: "Bilinmeyen durum",
      hint: `Sunucu durumu: ${state}`,
      tone: "neutral",
    }
  );
}

const relative = new Intl.RelativeTimeFormat("tr", { numeric: "auto", style: "long" });
const absolute = new Intl.DateTimeFormat("tr", {
  dateStyle: "medium",
  timeStyle: "short",
});

export function formatRelative(iso: string): string {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return iso;
  const seconds = Math.round((t - Date.now()) / 1000);
  const abs = Math.abs(seconds);
  if (abs < 60) return relative.format(seconds, "second");
  if (abs < 3600) return relative.format(Math.round(seconds / 60), "minute");
  if (abs < 86400) return relative.format(Math.round(seconds / 3600), "hour");
  if (abs < 2592000) return relative.format(Math.round(seconds / 86400), "day");
  return formatAbsolute(iso);
}

export function formatAbsolute(iso: string): string {
  const t = Date.parse(iso);
  return Number.isNaN(t) ? iso : absolute.format(new Date(t));
}

export function shortId(id: string): string {
  return id.length > 21 ? `${id.slice(0, 18)}…` : id;
}

export function byteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}
