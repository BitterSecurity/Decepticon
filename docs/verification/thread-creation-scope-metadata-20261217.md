# Thread scope at creation, 2026-12-17

Base: `origin/main` at `e8d34d94`. This change moves the known engagement,
workspace and assistant binding into each new CLI, TUI and MCP thread create
request. The TUI no longer starts a run after a failed metadata update because
there is no second write. Its explicit legacy-adoption update remains available.

Local checks on the task worktree:

- Python CLI and MCP affected tests: 54 passed. Three existing deprecation
  warnings appeared.
- TUI `useAgent` and `threadStore` tests: 91 passed after building the shared
  streaming library. `npm run typecheck --workspace @decepticon/cli` passed.
- Ruff check and format check on the four changed Python source and test files
  passed.
- The installed Python LangGraph SDK sent the exact metadata in one local
  `POST /threads` request and parsed the response. The installed TypeScript SDK
  did the same against a separate loopback HTTP listener.
- `git diff --check` passed.

These probes verify request construction, not persistence in a running
LangGraph or Quantum server. Existing CLI and MCP threads created without
metadata remain unbound. Their scope values do not prove which assistant ran,
so the read-only saved-session audit in draft PR #1444 cannot yet verify them.
