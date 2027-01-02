import { useEffect, useRef, useState } from "react";
import { composerPath, openComposer } from "../state/composerStorage.js";

export function useComposer(engagement: string) {
  const path = composerPath(engagement);
  const [editorError, setError] = useState("");
  const [savingPaused, setSavingPaused] = useState(false);
  const warning = savingPaused ? "Cannot read the saved draft. Draft saving is paused to preserve the original file." : "";
  const error = [warning, editorError].filter(Boolean).join(" ");
  const [value, setValue] = useState("");
  const [cursor, setCursorState] = useState(0);
  const history = useRef<readonly string[]>([]);
  const historyIndex = useRef(0);
  const savedDraft = useRef("");
  const storage = useRef<ReturnType<typeof openComposer> | undefined>(undefined);
  const currentValue = useRef(value);
  const currentCursor = useRef(cursor);
  const edits = useRef<{ readonly value: string; readonly cursor: number }[]>([]);
  currentValue.current = value;
  currentCursor.current = cursor;
  function setCursor(position: number) { currentCursor.current = position; setCursorState(position); }
  function replace(text: string) {
    if (text !== currentValue.current) edits.current = [...edits.current.slice(-99), snapshot()];
    currentValue.current = text; currentCursor.current = text.length; setValue(text); setCursorState(text.length);
  }
  function snapshot() { return { value: currentValue.current, cursor: currentCursor.current }; }
  function undo() {
    const previous = edits.current.pop();
    if (!previous) return;
    currentValue.current = previous.value; currentCursor.current = previous.cursor;
    setValue(previous.value); setCursorState(previous.cursor);
  }
  useEffect(() => {
    setError("");
    try {
      storage.current = openComposer(path);
      const stored = storage.current.memory;
      history.current = stored.history;
      historyIndex.current = stored.history.length;
      replace(stored.draft);
      setSavingPaused(false);
    } catch {
      // Both autosave and unmount must leave the original file recoverable.
      storage.current = undefined;
      setSavingPaused(true);
      history.current = [];
      historyIndex.current = 0;
      replace("");
    }
    edits.current = [];
  }, [path]);
  useEffect(() => {
    const file = storage.current;
    if (file?.path !== path) return;
    const persist = () => {
      try { file.save({ draft: currentValue.current, history: history.current }); }
      catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
    };
    const timer = setTimeout(persist, 200);
    return () => { clearTimeout(timer); };
  }, [value, path]);
  useEffect(() => () => {
    const file = storage.current;
    if (file?.path !== path) return;
    try {
      const copy = file.save({ draft: currentValue.current, history: history.current }, "close");
      if (copy) process.stderr.write(`Draft changed elsewhere. Unsent text saved in the composer directory as ${copy}\n`);
    } catch (cause) { process.stderr.write(`Unable to save prompt draft: ${cause instanceof Error ? cause.message : String(cause)}\n`); }
  }, [path]);
  function remember(text: string) {
    history.current = [...history.current.filter((item) => item !== text), text].slice(-200);
    historyIndex.current = history.current.length;
    savedDraft.current = "";
    replace("");
    edits.current = [];
  }
  function recall(direction: number) {
    if (historyIndex.current === history.current.length) savedDraft.current = currentValue.current;
    historyIndex.current = Math.max(0, Math.min(history.current.length, historyIndex.current + direction));
    replace(history.current[historyIndex.current] ?? savedDraft.current);
  }
  return { value, cursor, setCursor, replace, undo, snapshot, remember, recall, history, error, setError };
}
