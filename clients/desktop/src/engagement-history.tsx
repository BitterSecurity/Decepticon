import { Input } from "@base-ui/react/input";
import { Toggle } from "@base-ui/react/toggle";
import { findAll } from "highlight-words-core";
import { CircleAlert, MessageSquare, Search } from "lucide-react";
import { memo, useMemo, useRef, useState, type RefObject } from "react";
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

const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium" });

const HistoryTitle = memo(function HistoryTitle({ work, words }: { work: Work; words: string[] }) {
  const title = work.title.normalize();
  const created = Date.parse(work.created_at);
  return <span className="history-entry">
    <span className="history-title">{words.length ? findAll({
      textToHighlight: title, searchWords: words, autoEscape: true,
    }).map(({ start, end, highlight }) => highlight
      ? <mark key={start}>{title.slice(start, end)}</mark>
      : title.slice(start, end)) : title}</span>
    {Number.isFinite(created) && <time dateTime={work.created_at}>{dateFormat.format(created)}</time>}
  </span>;
});

export function EngagementHistory({ works, current, loading, failed, input, onSelect, onDismiss }: Props) {
  const [query, setQuery] = useState("");
  const results = useRef<HTMLDivElement>(null);
  const [attention, setAttention] = useState(false);
  const words = useMemo(() => Array.from(new Set(query.trim().normalize().split(/\s+/).filter(Boolean))), [query]);
  const resultsByTitle = useMemo(() => {
    if (!words.length) return works;
    const terms = words.map(word => word.toLowerCase());
    return works.filter(work => {
      const title = work.title.normalize().toLowerCase();
      return terms.every(term => title.includes(term));
    });
  }, [works, words]);
  const flagged = useMemo(() => resultsByTitle.filter(work => work.state === "needs_attention"), [resultsByTitle]);
  const matches = attention ? flagged : resultsByTitle;
  const empty = loading ? "Loading…" : failed ? "History unavailable"
    : words.length ? "No matching titles" : attention ? "Nothing needs attention" : "No engagements yet";

  return <nav className="engagement-history" aria-label="Engagements"
    onKeyDown={event => {
      if (event.nativeEvent.isComposing) return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (query) {
          setQuery("");
          input.current?.focus();
        } else if (attention) {
          setAttention(false);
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
    <div className="rail-heading">
      <span role="status">Engagements {loading || failed ? "" : matches.length}</span>
      {(flagged.length > 0 || attention) && <Toggle className="attention-filter" pressed={attention}
        aria-label="Needs attention only" title={attention ? "Show all matching titles" : "Needs attention only"}
        onPressedChange={setAttention}>
        <CircleAlert size={14} aria-hidden />{flagged.length}
      </Toggle>}
    </div>
    <div ref={results} className="rail-works" data-searching={words.length > 0 || attention}>
      {!matches.length && <span className="history-empty" role="status">{empty}</span>}
      {matches.map(work => <button key={work.id} type="button" className="rail-work"
        aria-current={current === work.id ? "page" : undefined} title={work.title} onClick={() => onSelect(work.id)}>
        {work.state === "needs_attention" ? <CircleAlert size={15} aria-label="Needs attention" /> : <MessageSquare size={15} aria-hidden />}
        <HistoryTitle work={work} words={words} />
      </button>)}
    </div>
  </nav>;
}
