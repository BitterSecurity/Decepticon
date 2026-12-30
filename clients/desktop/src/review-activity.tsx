import { Collapsible } from "@base-ui/react/collapsible";
import { Tabs } from "@base-ui/react/tabs";
import { ChevronDown, CircleCheck, CircleDashed, FileText, ListChecks, NotebookPen } from "lucide-react";
import { useRef, useState, type ReactNode } from "react";
import { DocumentBody } from "./document-body";
import "./review-activity.css";

export function ActivityDetails({ label, children, defaultOpen = false }: {
  label: string;
  children: ReactNode;
  defaultOpen?: boolean;
}) {
  return <Collapsible.Root className="review-activity" defaultOpen={defaultOpen}>
    <Collapsible.Trigger>
      <ListChecks size={17} aria-hidden />
      <span>{label}</span>
      <ChevronDown size={15} aria-hidden />
    </Collapsible.Trigger>
    <Collapsible.Panel className="review-detail">
      <div>{children}</div>
    </Collapsible.Panel>
  </Collapsible.Root>;
}

export const sampleChecks = [
  { title: "Account policy", reviewed: true },
  { title: "Session lifetime", reviewed: true },
  { title: "Audit retention", reviewed: false, finding: 0 },
  { title: "Recovery contacts", reviewed: false, finding: 1 },
];

const findings = [
  {
    name: "Audit retention is undocumented",
    description: "The policy lists logged events but omits the retention period.",
    action: "Record the approved duration and attach the policy reference.",
    source: "Audit policy · Section 4",
    excerpt: "Events: sign-in, sign-out, recovery.\nRetention period: not specified.",
  },
  {
    name: "Recovery contact is unassigned",
    description: "The staging account has no named backup owner.",
    action: "Assign a secondary contact and confirm the recovery procedure.",
    source: "Account directory · Staging",
    excerpt: "Primary owner: Service team\nRecovery contact: unassigned",
  },
];

export function SampleProgress() {
  return <ActivityDetails label="Sample plan · 2 of 4 reviewed">
    <ol className="review-checks">
      {sampleChecks.map(check => <li key={check.title}>
        {check.reviewed ? <CircleCheck size={15} aria-label="Reviewed" /> : <CircleDashed size={15} aria-label="Pending" />}
        {check.title}
      </li>)}
    </ol>
  </ActivityDetails>;
}

export function SampleReport({ section, onSectionChange, onAppend }: {
  section: string;
  onSectionChange: (value: string) => void;
  onAppend: (text: string) => void;
}) {
  const [source, setSource] = useState(0);
  const target = useRef<HTMLHeadingElement>(null);
  const returnTo = useRef<HTMLButtonElement>(null);
  function jump(index: number, showEvidence: boolean) {
    setSource(index);
    onSectionChange(showEvidence ? "Evidence" : "Findings");
    requestAnimationFrame(() => (showEvidence ? target : returnTo).current?.focus());
  }

  return <article className="sample-report">
    <span className="eyebrow">SAMPLE REPORT · STAGING</span>
    <h2>Access review</h2>
    <p>Two checks need evidence from the service owner.</p>
    <Tabs.Root value={section} onValueChange={onSectionChange}>
      <Tabs.List className="report-sections" aria-label="Report sections" activateOnFocus>
        {["Plan", "Findings", "Evidence"].map(item => <Tabs.Tab key={item} value={item}>{item}</Tabs.Tab>)}
        <Tabs.Indicator className="tool-indicator" />
      </Tabs.List>
      <Tabs.Panel value="Plan">
        <h3>Review plan</h3>
        <DocumentBody text={["| Control | Status |", "| --- | --- |",
          ...sampleChecks.map(check => `| ${check.title} | ${check.reviewed ? "Reviewed" : "Pending"} |`)].join("\n")} />
        <p>Next, confirm the missing details with the service owner before closing the review.</p>
      </Tabs.Panel>
      <Tabs.Panel value="Findings">
        <h3 className="sr-only">Findings</h3>
        {findings.map((finding, index) => <section key={finding.name}>
          <h4 data-finding={index} tabIndex={-1}><span>0{index + 1}</span>{finding.name}</h4>
          <p>{finding.description} {finding.action}</p>
          <button type="button" ref={index === source ? returnTo : undefined} onClick={() => jump(index, true)}>
            <FileText size={15} aria-hidden />{finding.source}
          </button>
        </section>)}
      </Tabs.Panel>
      <Tabs.Panel value="Evidence">
        {findings.map((finding, index) => <section key={finding.name}>
          <h4 tabIndex={-1} ref={index === source ? target : undefined}><span>0{index + 1}</span>{finding.source}</h4>
          <blockquote>{finding.excerpt}</blockquote>
          <div className="evidence-actions">
            <button type="button" onClick={() => jump(index, false)}>View finding 0{index + 1}</button>
            <button type="button" aria-label={`Add ${finding.source} to notes`} onClick={() => onAppend([
              `## ${finding.name}`, "", `**Source** · ${finding.source}`, "",
              ...finding.excerpt.split("\n").map(line => `> ${line}  `), "", `- ${finding.action}`,
            ].join("\n"))}><NotebookPen size={15} aria-hidden />Add to notes</button>
          </div>
        </section>)}
      </Tabs.Panel>
    </Tabs.Root>
  </article>;
}
