import { Menu } from "@base-ui/react/menu";
import { FileText, ListChecks, ShieldCheck } from "lucide-react";
import { type RefObject } from "react";
import { IconPlus } from "./toolbar-icons";
import "./composer-actions.css";

const templates = [
  {
    label: "Review scope",
    Icon: ShieldCheck,
    firstField: "Assets: ",
    text: "Summarize the authorized scope and flag anything that needs clarification.\nAssets: \nExclusions: \nReview window: ",
  },
  {
    label: "Organize evidence",
    Icon: ListChecks,
    text: "Group the evidence by finding. Separate confirmed observations from assumptions and list missing evidence.",
  },
  {
    label: "Draft report",
    Icon: FileText,
    text: "Draft a report with an executive summary, scope, findings, supporting evidence and recommended next steps.",
  },
];

type DraftProps = {
  input: RefObject<HTMLTextAreaElement | null>;
  draft: string;
  onChange: (text: string) => void;
};

function append({ input, draft, onChange }: DraftProps, { text, firstField }: typeof templates[number]) {
  const next = draft ? draft + "\n\n" + text : text;
  const cursor = firstField ? next.lastIndexOf(firstField) + firstField.length : next.length;
  onChange(next);
  requestAnimationFrame(() => {
    input.current?.focus();
    input.current?.setSelectionRange(cursor, cursor);
  });
}

export function DraftSuggestions(props: DraftProps) {
  return <div className="draft-suggestions" role="group" aria-label="Append to draft">
    {templates.map(template => <button key={template.label} type="button"
      title="Append to draft" onClick={() => append(props, template)}>
      <template.Icon size={15} aria-hidden />{template.label}
    </button>)}
  </div>;
}

export function ComposerActions(props: DraftProps) {
  const { input } = props;
  return <Menu.Root>
    <Menu.Trigger className="desktop-composer-icon" aria-label="Draft templates" title="Draft templates">
      <IconPlus />
    </Menu.Trigger>
    <Menu.Portal>
      <Menu.Positioner anchor={input} side="top" align="start" sideOffset={16} className="draft-positioner">
        <Menu.Popup className="draft-menu" finalFocus={input}>
          <Menu.Group>
            <Menu.GroupLabel>Append to draft</Menu.GroupLabel>
            {templates.map(template =>
              <Menu.Item key={template.label} onClick={() => append(props, template)}>
                <template.Icon size={16} aria-hidden />{template.label}
              </Menu.Item>)}
          </Menu.Group>
        </Menu.Popup>
      </Menu.Positioner>
    </Menu.Portal>
  </Menu.Root>;
}
