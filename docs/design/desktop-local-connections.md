# Desktop local connections

The Tauri host owns a typed connection profile. It stores public model and OpenShell settings in its app configuration directory and the API key in a separate private, revisioned file. Native status returns the public fields and a key-present flag; it never returns the secret or its path. The first desktop screen reads native status before opening the work child. Until that read resolves, no work controls are rendered. When setup is missing, the connection panel is the only rendered view.

On child spawn, Tauri reads one validated profile and injects model and gateway variables only into `work_server`. Intake and Start use their existing child-local configuration paths. A native mutex serializes settings writes. A save does not restart or kill an existing work child. If a child is open, the UI asks the operator to close and reopen the desktop app before changes take effect. Replacing a key creates a new file, so a running child retains its original key path. Older revisions are kept until a future safe cleanup can prove no child is using them.

The browser preview has no native connection save. Existing inherited environment remains usable when it contains complete model and pinned OpenShell configuration. A saved profile takes precedence over the inherited environment. The optional browser provider supports `none` and `obscura` only.

This setup does not install or start an OpenShell gateway, provision an API key, or prove model reachability. Start still performs its own gateway health and RoE admission checks.
