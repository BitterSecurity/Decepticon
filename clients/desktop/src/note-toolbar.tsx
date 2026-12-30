import "@github/markdown-toolbar-element";
import { createElement, type ReactNode } from "react";
import { Bold, Code, Heading2, Italic, List, Quote } from "lucide-react";

const formats = [
  ["md-header", "Heading", Heading2],
  ["md-bold", "Bold", Bold],
  ["md-italic", "Italic", Italic],
  ["md-quote", "Quote", Quote],
  ["md-unordered-list", "List", List],
  ["md-code", "Code", Code],
] as const;

export default function NoteToolbar({ field }: { field: string }): ReactNode {
  return createElement("markdown-toolbar", { for: field, "aria-label": "Format notes" },
    formats.map(([tag, title, Icon]) => createElement(tag, {
      key: tag, title, role: "button", tabIndex: -1, "aria-label": title, level: tag === "md-header" ? 2 : undefined,
    }, <Icon size={16} aria-hidden />)));
}
