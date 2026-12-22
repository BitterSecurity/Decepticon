import { stripVTControlCharacters } from "node:util";

export function blueDisplayText(value: string | undefined, max: number): string {
  if (!value) return "";
  // Blue observation text is untrusted terminal input, not controls or markup.
  const text = stripVTControlCharacters(value.slice(0, max + 1))
    .replace(/[\p{Cc}\p{Bidi_Control}]/gu, " ").trim();
  return value.length > max ? `${text.slice(0, max)}…` : text;
}
