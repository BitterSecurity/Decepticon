# Decepticon examples

The local blue sensor stack moved to the defensive sibling project
[BitterSecurity/AutoBot](https://github.com/BitterSecurity/AutoBot)
(`examples/local-sensor` there) — see the AutoBot repository for the sensor,
compose overlays and the blue-only agent runtime.

The v3.0.0 TUI's `/blue` surfaces consume a running external AutoBot sensor
stack. The `decepticon[blue]` extra belongs to the separate Python framework
path; it is not installed by the v3 OSS launcher.
