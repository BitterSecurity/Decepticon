import { memo, type ReactNode } from "react";
import { compiler, type MarkdownToJSX } from "markdown-to-jsx/react";
import "./document-body.css";

// Reports can quote untrusted pages. Keep references readable without creating
// links, requesting images, or interpreting HTML as application UI.
const options: MarkdownToJSX.Options = {
  disableParsingRawHTML: true,
  disableAutoLink: true,
  forceBlock: true,
  sanitizer: () => null,
  overrides: {
    a: ({ children }: { children?: ReactNode }) => <span>{children}</span>,
    img: ({ alt }: { alt?: string }) => <span>[Image: {alt || "not loaded"}]</span>,
    table: ({ children }: { children?: ReactNode }) =>
      <div className="document-table" role="region" aria-label="Table" tabIndex={0}>
        <table>{children}</table>
      </div>,
  },
};

export const DocumentBody = memo(function DocumentBody({ text }: { text: string }) {
  let content: ReactNode;
  try {
    content = compiler(text, options);
  } catch {
    return <div className="document-plain">{text}</div>;
  }
  return <div className="document-body">{content}</div>;
});
