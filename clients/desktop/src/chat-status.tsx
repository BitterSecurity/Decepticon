import { Meter } from "@base-ui/react/meter";
import { CircleAlert, CircleHelp, CirclePause, CircleCheck, LoaderCircle, RefreshCw, Info } from "lucide-react";
import { ActivityDetails } from "./review-activity";
import type { ExecutionContent, ExecutionEvent, IntakeStatus, IntakeTurn } from "./work-api";
import "./chat-status.css";

function ReviewQuestions({ questions }: Pick<ExecutionContent, "questions">) {
  if (!questions?.length) return <div className="bubble">Question paused</div>;
  return <div className="status-card review-questions">
    <div className="status-caption"><CircleHelp size={16} aria-hidden />Question · Read only</div>
    {questions.map(question => <section key={question.id}>
      {question.header && <strong>{question.header}</strong>}
      <p>{question.question}</p>
      {!!question.options?.length && <ul>{question.options.map((option, index) =>
        <li key={index}><b>{option.label}</b>{option.description && ": " + option.description}</li>
      )}</ul>}
      {(question.multi_select || question.allow_other) && <small>
        {[question.multi_select && "multi-select", question.allow_other && "allow other answers"].filter(Boolean).join(" · ")}
      </small>}
    </section>)}
  </div>;
}

function Budget({ content }: { content: ExecutionContent }) {
  const { exhausted, used_pct, spent_usd, cap_usd } = content;
  const percentage = Number(used_pct);
  const measured = used_pct != null && String(used_pct).trim() !== "" && Number.isFinite(percentage) && percentage >= 0;
  return <div className="status-card run-budget" data-exhausted={!!exhausted}>
    <div>
      <strong>{exhausted ? "Event budget exhausted" : "Event budget"}{measured && " " + used_pct + "%"}</strong>
      {spent_usd != null && cap_usd != null ? <span>{spent_usd} / {cap_usd} USD</span> :
        spent_usd != null ? <span>{spent_usd} USD spent</span> :
        cap_usd != null ? <span>{cap_usd} USD limit</span> :
        !measured && !exhausted ? <span>Usage unavailable</span> : null}
    </div>
    {measured && <Meter.Root value={percentage} aria-label="Event budget used" getAriaValueText={() => used_pct + "%"}>
      <Meter.Track className="budget-track"><Meter.Indicator /></Meter.Track>
    </Meter.Root>}
  </div>;
}

function isToolResult(event: ExecutionEvent) {
  return ["tool_result", "bash_result", "subagent_tool_result"].includes(event.content.type);
}

function ToolResults({ events }: { events: ExecutionEvent[] }) {
  const multiple = events.length > 1;
  const title = multiple ? `${events.length} tool results` : events[0].content.tool_name || "Tool output";
  return <ActivityDetails label={title} defaultOpen>
    {events.map(({ sequence, content }) => {
      const output = content.type === "subagent_tool_result"
        ? [content.agent, content.tool_args, content.status, content.content]
        : [content.phase, content.content];
      return <div className="recorded-output" key={sequence}>
        {multiple && <strong>{content.tool_name || "Tool output"}</strong>}
        <pre>{output.filter(Boolean).join(" ")}</pre>
        {content.truncated && <small>Output truncated</small>}
      </div>;
    })}
  </ActivityDetails>;
}

export function ExecutionLog({ events }: { events: ExecutionEvent[] }) {
  const rows: (ExecutionEvent | ExecutionEvent[])[] = [];
  for (const event of events) {
    const previous = rows.at(-1);
    if (!isToolResult(event)) rows.push(event);
    else if (Array.isArray(previous)) previous.push(event);
    else rows.push([event]);
  }
  return rows.map(row => <div key={Array.isArray(row) ? row[0].sequence : row.sequence} className="bubble-row assistant">
    {Array.isArray(row) ? <ToolResults events={row} /> : <ExecutionMessage event={row} />}
  </div>);
}

function ExecutionMessage({ event }: { event: ExecutionEvent }) {
  const { content } = event;
  const { type, tool_name, status, phase, code, detail } = content;
  if (type === "ask_user_question") return <ReviewQuestions questions={content.questions} />;
  if (type === "budget") return <Budget content={content} />;
  if (type === "status" && status === "paused") {
    return <div className="status-card run-paused">
      <div className="status-caption"><CirclePause size={16} aria-hidden />Run paused</div>
      {detail && <p>{detail}</p>}
      {code && <code>{code}</code>}
    </div>;
  }
  if (type === "ai_message") {
    return <div className="bubble">{[tool_name, phase, content.content].filter(Boolean).join(" ")}</div>;
  }
  if (["subagent_start", "subagent_message", "subagent_tool_call", "subagent_end"].includes(type)) {
    return <div className="bubble">
      {content.agent && <div className="agent-label">{content.agent}</div>}
      {[tool_name, content.tool_args, status, content.content].filter(Boolean).join(" ")}
    </div>;
  }
  return <div className="bubble">{[status, code, detail].filter(Boolean).join(" ") || event.kind}</div>;
}

export function IntakeNotice({ preview, status, turns, onOpenSettings }: {
  preview: boolean;
  status: IntakeStatus | null;
  turns: IntakeTurn[];
  onOpenSettings: () => void;
}) {
  const failed = turns.some(turn => turn.state === "uncertain");
  const review = turns.some(turn => turn.state === "blocked");
  const pending = turns.some(turn => turn.state === "pending" || turn.state === "running");
  const [Icon, label] = preview ? [Info, "Browser preview saves messages in this tab. AI intake is unavailable here."] :
    review ? [CircleAlert, "Intake needs review before continuing."] :
    failed ? [CircleAlert, "The model did not reply. Your message is saved. Test the model connection to try again."] :
    status === null ? [LoaderCircle, "Checking AI intake readiness…"] :
    status.configured === false ? [Info, "Connect a model to get replies. Messages remain saved on this device."] :
    pending ? [LoaderCircle, "Decepticon is preparing a reply."] : [CircleCheck, "AI intake is ready."];
  const settings = !preview && !review && (failed || status?.configured === false);
  return <div className="pending-note"><Icon size={14} aria-hidden /><span>{label}</span>
    {settings && <button type="button" onClick={onOpenSettings}>Model settings</button>}
  </div>;
}

export function ChatError({ message, retry }: { message: string; retry: () => void }) {
  return <div className="chat-error" role="alert">
    <CircleAlert size={16} aria-hidden />
    <span>{message}</span>
    <button type="button" onClick={retry}><RefreshCw size={13} aria-hidden />Retry</button>
  </div>;
}
