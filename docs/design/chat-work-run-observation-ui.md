# Read saved run observations in a work

The desktop needs to reopen a work and show saved Quantum observations without starting or replaying an agent.

Two shapes were considered. The renderer could pass an intent and generation when requesting event pages. That would make the UI retain authority-shaped identifiers and complicate switching works. The chosen request passes only the selected work ID and a bounded cursor. The trusted work server selects the latest run for that work and reads events using its stored intent and generation.

The native host returns the literal run state and typed assistant, progress, finding, evidence, and status records. A work without a run stays empty. The browser preview returns an empty run, with no synthetic findings. Historical reads remain available after approval expires or the run needs attention. The native cursor reads at most four events per request because an event can hold 256 KiB and the stdio frame limit is 8 MiB. One request per selected work owns the initial load, poll, or next page. A new selection invalidates the old request. The UI polls only while the stored state is claimed.

This read path does not grant execution. A later Start flow must connect the one sandbox, graph, and terminal run state before controls appear.
