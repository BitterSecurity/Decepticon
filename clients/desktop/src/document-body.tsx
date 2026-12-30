import { lazy, memo, Suspense } from "react";
import "./document-body.css";

function PlainText({ text }: { text: string }) {
  return <div className="document-plain">{text}</div>;
}

// Keep the initial composer independent of the Markdown parser.
const MarkdownContent = lazy(() => import("./markdown-content").catch(() => ({ default: memo(PlainText) })));

export function DocumentBody({ text }: { text: string }) {
  return <Suspense fallback={<PlainText text={text} />}>
    <MarkdownContent text={text} />
  </Suspense>;
}
