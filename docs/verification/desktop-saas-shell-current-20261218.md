# Desktop lake shell on current native Work host

This change adapts the day and night lake shell from desktop draft #1601 to
the native Work host merged in #1629. The application keeps its protected
Rust service connection and saved-message flow. It adds the two SaaS scene
variants, a persistent appearance picker in the engagement rail, and a
composer that grows with its text and panel width. The existing user and
assistant rows are siblings, so saved replies align with the conversation.
The photograph sources and licenses are recorded in
`clients/desktop/src/assets/backgrounds/ATTRIBUTION.md`.

At a 1120 × 780 desktop viewport in Ego Lite, the browser preview created
two Works and rendered the selected one in both appearances. Switching to
day, reloading, and then switching to night and reloading preserved the
selected Work, the appearance and the unsent draft. A 618-character draft
grew the textarea from 72 to 141 px. With a separate long draft, opening the
details panel reduced composer width from 750 to 542 px and changed textarea
height from 102 to 141 px. Escape closed the panel and returned focus to its
trigger. Collapsing the rail changed the grid to 60 px + 1060 px.

- [Day Work](screenshots/desktop-saas-current-day-20261218.png)
- [Night Work](screenshots/desktop-saas-current-night-20261218.png)
- [Night details](screenshots/desktop-saas-current-details-20261218.png)

The screenshot files are 1120 × 780 and their originals are retained under
`C:\Users\<user>\Pictures\Screenshots\decepticon-pr1601-final-*-1120.png`.
`npm run typecheck -w @decepticon/desktop` and `git diff --check` passed.
This browser preview stores its Works in the tab and does not exercise the
installed Tauri host. It also does not simulate AI interview, RoE approval,
sandbox admission or instrument views. Those features remain unavailable in
this shell. The saved appearance follows the user's explicit choice; when
there is no saved choice the app reads the OS appearance at launch.
