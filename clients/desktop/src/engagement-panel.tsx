import { DocumentBody } from "./document-body";
import { Tabs } from "@base-ui/react/tabs";
import { WorkGlassUnderlay } from "./glass/underlay";
import { browserPreview } from "./work-api";
import { Columns2, BookOpen, ChevronRight, FileText, Globe, LockKeyhole, ShieldCheck, SquareTerminal, X } from "lucide-react";
import { useState, type Ref } from "react";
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
  tool: string;
  onToolChange: (tool: string) => void;
  response?: string | null;
  work: Work | null;
  status: string | null;
  notes: Map<string, string>;
  closeRef: Ref<HTMLButtonElement>;
  onResize: () => void;
  onClose: () => void;
};

export function EngagementPanel({ tool, onToolChange, response, work, status, notes, closeRef, onResize, onClose }: Props) {
  const [reading, setReading] = useState(false);
  const [text, setText] = useState(() => work ? notes.get(work.id) ?? "" : "");
  return <aside className="detail-panel engagement-tools" aria-label="Engagement details">
    <Tabs.Root className="tool-stage" value={tool} onValueChange={value => onToolChange(value)}>
      <div className="detail-header">
        <strong>Workspace</strong>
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
        {browserPreview ? <SampleWindow terminal={name === "Terminal"} /> : <>
        <span className="eyebrow">NO SESSION</span>
        <h2>{name} disconnected</h2>
        <p>{name === "Browser" ? "No browser capture is available for review." : "No terminal output is available for review."}</p>
        <p>This panel has no access to a live {name.toLowerCase()}.</p>
      </>}
      </Tabs.Panel>)}
      <Tabs.Panel value="Report">
        {response ? <article><span className="eyebrow">ASSISTANT RESPONSE</span><DocumentBody text={response} /></article> :
          browserPreview ? <article className="sample-report">
            <span className="eyebrow">SAMPLE REPORT · STAGING</span>
            <h2>Access review</h2>
            <DocumentBody text={`Two of four checks are complete. The remaining items need evidence from the service owner.

| Control | Status |
| --- | --- |
| Account policy | Reviewed |
| Session lifetime | Reviewed |
| Audit retention | Pending |
| Recovery contacts | Pending |

### Findings

#### 01　Audit retention is undocumented

The sample policy lists logged events but omits the retention period. Record the approved duration and attach the policy reference.

#### 02　Recovery contact is unassigned

The staging account has no named backup owner. Assign a secondary contact and confirm the recovery procedure.`} />
          </article> : <p>Open a long assistant response in chat to read it here.</p>}
      </Tabs.Panel>
      <Tabs.Panel value="Notes">
        <div className="note-heading"><strong>Field notes</strong>
          {work && <button type="button" onClick={() => setReading(!reading)}>{reading ? "Edit" : "Read"}</button>}
        </div>
        {!work ? <p>Send the first message to start notes for this engagement.</p> : <>
          <p>Markdown draft. Cleared on reload or exit.</p>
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

function SampleWindow({ terminal }: { terminal: boolean }) {
  return <div className="sample-window">
    <div className="sample-bar">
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
        {["Account policy", "Session lifetime", "Audit retention", "Recovery contacts"].map((label, index) =>
          <div className="sample-item" key={label}>{label}<span>{index < 2 ? "Reviewed" : "Pending"}</span></div>)}
      </section>}
  </div>;
}

export function ReportCard({ title, description, onOpen }: {
  title: string;
  description: string;
  onOpen: () => void;
}) {
  return <button className="report-card" type="button" onClick={onOpen}>
    <FileText aria-hidden />
    <span><strong>{title}</strong><small>{description}</small></span>
    <ChevronRight size={16} aria-hidden />
  </button>;
}
