import type { UpdateView, WorkspaceView } from "./workspace-view";
import { SampleReport, sampleChecks } from "./review-activity";
import { DocumentBody } from "./document-body";
import { Tabs } from "@base-ui/react/tabs";
import { WorkGlassUnderlay } from "./glass/underlay";
import { browserPreview } from "./work-api";
import { Columns2, BookOpen, Pencil, ChevronRight, FileText, Globe, LockKeyhole, ShieldCheck, SquareTerminal, X } from "lucide-react";
import { animate } from "motion/mini";
import { useCallback, useLayoutEffect, useRef, useState, type Ref } from "react";
import type { Work } from "./work-api";
import "./engagement-panel.css";

const tools = [
  { name: "Scope", Icon: ShieldCheck },
  { name: "Browser", Icon: Globe },
  { name: "Terminal", Icon: SquareTerminal },
  { name: "Report", Icon: BookOpen },
  { name: "Notes", Icon: FileText },
];

type Props = {
  view: WorkspaceView;
  updateView: UpdateView;
  positions: Map<string, number>;
  loadingDocument: boolean;
  response?: string | null;
  work: Work | null;
  status: string | null;
  notes: Map<string, string>;
  closeRef: Ref<HTMLButtonElement>;
  onResize: () => void;
  onClose: () => void;
};

export function EngagementPanel({ view, updateView, response, work, status, notes, positions, loadingDocument, closeRef, onResize, onClose }: Props) {
  const { tool, reading, documentId, reportSection } = view;
  const workId = work?.id;
  const reportPosition = useReadingPosition(positions,
    response && workId && documentId ? JSON.stringify(["response", workId, documentId]) : null);
  const notesPosition = useReadingPosition(positions,
    reading && workId ? JSON.stringify(["notes", workId]) : null);
  const [text, setText] = useState(() => work ? notes.get(work.id) ?? "" : "");
  const stage = useRef<HTMLDivElement>(null);
  const pendingFinding = useRef<number | null>(null);

  useLayoutEffect(() => {
    // Base UI can leave the previous panel mounted and inert during a switch.
    let cancel: (() => void) | undefined;
    const frame = requestAnimationFrame(() => {
      const panel = stage.current?.querySelector<HTMLElement>(":scope > [role=tabpanel]:not([hidden],[inert])");
      if (!panel) return;
      if (tool === "Report" && pendingFinding.current !== null) {
        panel.querySelector<HTMLElement>(`[data-finding="${pendingFinding.current}"]`)?.focus();
      }
      pendingFinding.current = null;
      if (!panel.animate || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
      const animation = animate(panel, {
        opacity: [0.72, 1], transform: ["translateY(5px)", "translateY(0px)"],
      }, { duration: 0.22, ease: [0.2, 0.7, 0.2, 1] });
      cancel = () => animation.cancel();
    });
    return () => {
      cancelAnimationFrame(frame);
      cancel?.();
    };
  }, [tool]);

  return <aside className="detail-panel engagement-tools" aria-label="Engagement details">
    <Tabs.Root ref={stage} className="tool-stage" value={tool} onValueChange={value => updateView({ tool: value })}>
      <div className="detail-header">
        <strong title={work?.title}>{work?.title || "Workspace"}</strong>
        <span>{browserPreview ? "Sample · Offline" : "Offline"}</span>
        <button type="button" onClick={onResize} aria-label="Toggle workspace size" title="Toggle workspace size"><Columns2 size={16} /></button>
        <button ref={closeRef} type="button" onClick={onClose} aria-label="Close engagement details"><X size={17} /></button>
      </div>
      <div className="tool-dock">
        <WorkGlassUnderlay radius={20} surface="control" />
        <Tabs.List className="tool-list" aria-label="Engagement tools" activateOnFocus>
          {tools.map(({ name, Icon }) => <Tabs.Tab key={name} value={name}>
            <Icon size={19} aria-hidden />{name}
          </Tabs.Tab>)}
          <Tabs.Indicator className="tool-indicator" />
        </Tabs.List>
      </div>
      <Tabs.Panel value="Scope">
        <span className="eyebrow">CURRENT ENGAGEMENT</span>
        <h2>{work?.title ?? "Define the scope"}</h2>
        {status && <p>{status}</p>}
        <p>{work ? "Scope review will appear here when available." : "Describe the authorized assets, exclusions and testing window in chat."}</p>
        <div className="scope-gate"><LockKeyhole size={15} />Execution requirements</div>
        <p>Runs and findings require approved scope and an isolated sandbox.</p>
      </Tabs.Panel>
      {["Browser", "Terminal"].map(name => <Tabs.Panel key={name} value={name}>
        {browserPreview ? <div className="sample-desktop">
          <SampleWindow terminal={name === "Terminal"} onFinding={work ? undefined : index => {
            pendingFinding.current = index;
            updateView({ tool: "Report", reportSection: "Findings" });
          }} />
        </div> : <>
        <span className="eyebrow">NO SESSION</span>
        <h2>{name} disconnected</h2>
        <p>{name === "Browser" ? "No browser capture is available for review." : "No terminal output is available for review."}</p>
        <p>This panel has no access to a live {name.toLowerCase()}.</p>
      </>}
      </Tabs.Panel>)}
      <Tabs.Panel value="Report" key={documentId} ref={reportPosition}>
        {response ? <article><span className="eyebrow">ASSISTANT RESPONSE</span><DocumentBody text={response} /></article> :
          documentId !== null ? <p role="status">{loadingDocument ? "Opening response…" : "This response is unavailable."}</p> :
          browserPreview && !work ? <SampleReport section={reportSection} onSectionChange={reportSection => updateView({ reportSection })} /> :
          <p>Open a long assistant response in chat to read it here.</p>}
      </Tabs.Panel>
      <Tabs.Panel value="Notes" className="notes-page" ref={notesPosition}>
        <div className="note-heading"><h2>Field notes</h2>
          {work && <button type="button" onClick={() => updateView({ reading: !reading })}>
            {reading ? <Pencil size={14} aria-hidden /> : <BookOpen size={14} aria-hidden />}
            {reading ? "Edit" : "Read"}
          </button>}
        </div>
        {!work ? <p>Send the first message to start notes for this engagement.</p> : <>
          <p className="note-notice">Temporary Markdown draft · Clears on reload or exit</p>
          {reading ? <article><DocumentBody text={text || "No notes yet."} /></article> :
            <textarea aria-label="Field notes" spellCheck={false} placeholder="Record observations, evidence references and open questions…"
              value={text} onChange={event => {
                const value = event.target.value;
                notes.set(work.id, value);
                setText(value);
              }} />}
        </>}
      </Tabs.Panel>
    </Tabs.Root>
  </aside>;
}

// Tabs unmount when hidden. Reattach only after the selected document is ready.
function useReadingPosition(positions: Map<string, number>, key: string | null) {
  return useCallback((node: HTMLDivElement | null) => {
    if (!node || key === null) return;
    node.scrollTop = positions.get(key) ?? 0;
    const remember = () => positions.set(key, node.scrollTop);
    node.addEventListener("scroll", remember);
    return () => node.removeEventListener("scroll", remember);
  }, [key, positions]);
}

function SampleWindow({ terminal, onFinding }: { terminal: boolean; onFinding?: (index: number) => void }) {
  return <div className="sample-window">
    <div className="sample-bar">
      <span className="window-grip" aria-hidden="true" />
      {terminal ? <SquareTerminal size={15} /> : <LockKeyhole size={14} />}
      {terminal ? "Terminal · Recorded example" : "access.example / reviews"}
    </div>
    {terminal ? <pre>{`Sample transcript · No shell connected

$ cat review.txt
Access review / Staging

Account policy     Reviewed
Session lifetime   Reviewed
Audit retention    Pending
Recovery contacts  Pending

2 of 4 checks reviewed`}</pre> :
      <section>
        <div className="sample-brand"><ShieldCheck size={19} />Northstar <span>/ Security</span></div>
        <h2>Access review</h2>
        <p>Staging environment</p>
        <div className="sample-progress">Review checklist <span>2 of 4</span></div>
        <progress value={2} max={4} aria-label="Checks reviewed" />
        {sampleChecks.map(({ title, reviewed, finding }) =>
          finding !== undefined && onFinding ?
            <button className="sample-item" type="button" key={title} onClick={() => onFinding(finding)}>
              {title}<span>View finding <ChevronRight size={14} aria-hidden /></span>
            </button> :
            <div className="sample-item" key={title}>{title}<span>{reviewed ? "Reviewed" : "Pending"}</span></div>)}

      </section>}
  </div>;
}

export function ReportCard({ title, description, onOpen }: {
  title: string;
  description: string;
  onOpen: (trigger: HTMLButtonElement) => void;
}) {
  return <button className="report-card" type="button" onClick={event => onOpen(event.currentTarget)}>
    <FileText aria-hidden />
    <span><strong>{title}</strong><small>{description}</small></span>
    <ChevronRight size={16} aria-hidden />
  </button>;
}
