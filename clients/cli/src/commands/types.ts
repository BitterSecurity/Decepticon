import type { TokenUsageSummary } from "./cost.js";

export interface ChoicePickerRequest {
  readonly title: string;
  readonly options: readonly { readonly label: string; readonly value: string; readonly description?: string }[];
  readonly onSelect: (value: string) => void | Promise<void>;
}

/**
 * Command type definitions for the Decepticon CLI slash command system.
 *
 * Simplified from Claude Code's three-type system (prompt/local/local-jsx)
 * to a single `Command` interface — all commands execute locally.
 */

/** Context passed to command handlers. */
export interface CommandContext {
  readonly openPicker?: (request: ChoicePickerRequest) => void;
  /** Latest per-model token totals exposed by the agent hook's runtime status. */
  readonly costUsage?: TokenUsageSummary | null;
  readonly runLocalCommand?: (name: "status" | "doctor" | "sessions" | "export" | "queue" | "alerts" | "blue-inbox", args: string) => void | Promise<void>;
  /** Add a system event to the activity stream. */
  addSystemEvent: (content: string) => void;
  /** Clear all events from the activity stream. */
  clearEvents: () => void;
  /** Submit a message to the agent. */
  submit: (input: string) => void;
  selectAssistant?: (assistantId: string, commit?: () => Promise<void>) => boolean | Promise<boolean>;
  mutateWorkspace?: (commit: () => Promise<void>) => Promise<boolean>;
  restoreSession?: (threadId: string) => void;
  terminalCommand?: (name: "tui" | "mouse", value: string) => void;
  /** Resume a paused run with optional feedback (internal lifecycle). */
  resume: (value?: string) => void;
  /** Exit the application. */
  exit: () => void;
}

/** Result of executing a command. */
export interface CommandResult {
  /** If true, submit args as a message to the agent after handling. */
  shouldSubmit?: boolean;
}

/** A slash command definition. */
export interface Command {
  readonly complete?: (args: string) => readonly string[];
  /** Internal name used for lookup (e.g. "help"). */
  name: string;
  /** User-facing description shown in autocomplete and /help. */
  description: string;
  /** Alternative names that also trigger this command. */
  aliases?: string[];
  /** Hint for expected arguments (e.g. "<path>"). */
  argumentHint?: string;
  /** Whether the command is hidden from autocomplete. */
  isHidden?: boolean;
  /** Execute the command. */
  execute: (args: string, context: CommandContext) => CommandResult | void | Promise<CommandResult | void>;
}
