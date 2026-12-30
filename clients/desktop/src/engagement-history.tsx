import { Input } from "@base-ui/react/input";
import { CircleAlert, MessageSquare, Search } from "lucide-react";
import { useRef, useState, type RefObject } from "react";
import type { Work } from "./work-api";

type Props = {
  works: Work[];
  current: string | null;
  loading: boolean;
  failed: boolean;
  input: RefObject<HTMLInputElement | null>;
  onSelect: (id: string) => void;
  onDismiss: () => void;
};

export function EngagementHistory({ works, current, loading, failed, input, onSelect, onDismiss }: Props) {
  const [query, setQuery] = useState("");
  const results = useRef<HTMLDivElement>(null);
  const term = query.trim().normalize().toLocaleLowerCase();
  const matches = term ? works.filter(work => work.title.normalize().toLocaleLowerCase().includes(term)) : works;
  const empty = loading ? "Loading…" : failed ? "History unavailable" : term ? "No matching titles" : "No engagements yet";

  return <section className="engagement-history" aria-label="Engagements"
    onKeyDown={event => {
      if (event.nativeEvent.isComposing) return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (query) {
          setQuery("");
          input.current?.focus();
        } else onDismiss();
      }
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const rows = Array.from(results.current?.querySelectorAll("button") ?? []);
        const index = rows.findIndex(button => button === event.target);
        const next = event.key === "ArrowDown" ? index + 1 : index === -1 ? rows.length - 1 : index - 1;
        (rows[next] ?? input.current)?.focus();
      }
    }}>
    <label className="history-filter">
      <Search size={15} aria-hidden />
      <Input ref={input} type="search" aria-label="Search engagements" placeholder="Search titles"
        autoComplete="off" spellCheck={false} value={query} onChange={event => setQuery(event.target.value)}
        onKeyDown={event => {
          if (event.key === "Enter" && !event.nativeEvent.isComposing && matches.length === 1) onSelect(matches[0].id);
        }} />
    </label>
    <div className="rail-heading">Engagements <span role="status">{matches.length || ""}</span></div>
    <div ref={results} className="rail-works">
      {!matches.length && <span className="history-empty" role="status">{empty}</span>}
      {matches.map(work => <button key={work.id} type="button" className="rail-work"
        aria-current={current === work.id ? "page" : undefined} title={work.title} onClick={() => onSelect(work.id)}>
        {work.state === "needs_attention" ? <CircleAlert size={15} aria-label="Needs attention" /> : <MessageSquare size={15} aria-hidden />}
        <span>{work.title}</span>
      </button>)}
    </div>
  </section>;
}
