# Desktop work screen

The default desktop surface is a work list beside a chat. One work is one
engagement. A user writes the first message before there is a work; the native
host commits it through `work_create`, then the renderer selects the returned
ID and asks the host to provision its local paths. The rail pages older works
through the service's 100-row limit. A failed create retains the
draft and request ID so an exact retry is idempotent. A failed provision leaves
the saved work visible with a retry action. Selecting a work reads its current
state and saved first message from the host instead of assuming renderer state
is durable.

The left rail names works, the middle shows the saved conversation entry, and
the right panel shows current preparation and authorization state. The visual
language uses Decepticon coral as an accent, glass on shell and composer, and
solid text surfaces for the actual message and state. The existing Soundwave
planning preview remains reachable under **Open session preview** while the
work intake graph is connected. Its sessions are not presented as works.

Only the first turn is connected in this unit. Later chat turns, RoE review,
runs, findings, evidence and sandbox controls have no authority or data source
here; the UI says when those steps are unavailable. Per-work unsent drafts stay
in React memory while this window is open. They are not stored in trusted work
state or sent to the agent. The browser development build uses an explicitly
labeled `sessionStorage` demo adapter so desktop rendering can be checked
quickly. Native Tauri commands never use that adapter. The desktop host and
its packaged service binary require separate integration verification.
