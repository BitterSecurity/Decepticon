# Blue Cell integration

Source Quantum includes the `autobot` graph in
`runtime/quantum-agent`. The local sensor stays with
[BitterSecurity/AutoBot](https://github.com/BitterSecurity/AutoBot). Current
Decepticon source has no `decepticon.agents.standard.blue_cell` factory and no
built-in local sensor implementation.

## Installation and graph ownership

`/mode blue` selects `autobot`. Source Quantum registers that graph when
`DECEPTICON_ENABLE_BLUE=1` and `DECEPTICON_BLUE_MODEL` or `AUTOBOT_MODEL` is set.
Source Compose does not install `bs-autobot`. Startup fails if Blue is enabled
and no model name is set.

Published `v2.2.2` still uses the Python path. That release installs
`bs-autobot` when `DECEPTICON_ENABLE_BLUE=1`. `decepticon[blue]` still declares
the optional `bs-autobot` dependency for that Python package path. The local
sensor stack stays with AutoBot.

## Sensor and CLI integration

The terminal reads AutoBot's sensor and monitor APIs over HTTP. It does not
start containers. Follow the [AutoBot sensor setup](https://github.com/BitterSecurity/AutoBot/tree/main/examples/local-sensor)
on the host. Review the Compose file, its build inputs and environment before
running it. Keep them outside client-writable workspaces. Compose has the
privileges of your local container engine.

After starting the core network, use absolute paths on the host. Repeat
`--file` for reviewed overlays in the same order on every invocation. Configure
the local upstream and optional host log path according to AutoBot's guide.
The launcher uses a separate project with the core project name plus `-blue`.

```sh
decepticon blue start --file /opt/autobot/examples/local-sensor/compose.runtime.yaml
decepticon blue status --file /opt/autobot/examples/local-sensor/compose.runtime.yaml
decepticon blue stop --file /opt/autobot/examples/local-sensor/compose.runtime.yaml
```

While the stack is running, use the following in the terminal client.

```text
/blue status
/blue verify
/blue sources
/blue incidents
/blue analyze
```

If the engine or Compose provider is unsupported, manage AutoBot separately
and set `BLUE_SENSOR_URL` and `BLUE_MONITOR_URL` for the client. The terminal
reports receiver measurements. It cannot verify host mount paths. The old
`/blue up` and `/blue stop` commands now display host instructions.

`/blue engagement create --label <label> --target 127.0.0.1:3000` previews a
Blue-owned configuration; `--confirm` materializes it. The Python configuration
adapter loads `autobot.bluecell.engagement_config` and reports an install hint
when AutoBot is unavailable. Existing reviewed configuration is not overwritten.

## Incident inbox

In Blue mode, `/blue inbox` groups the retained notifications by incident and
opens the latest updates in time order. The inbox distinguishes no retained
updates from an unavailable monitor or observation gap. `/alerts` still opens
the retained timeline. The inbox is not a complete query of incident history;
`/blue incidents` lists the incidents stored by the monitor.

Use `/blue bookmark <incident-id>` to save a retained incident,
`/blue bookmarks` to reopen saved IDs, and `/blue unbookmark <incident-id>` to
remove one. If another client changes the same bookmark list concurrently,
retry the rejected command. Older versions can remain in private local state
after removal.
Bookmarks store only IDs in the local CLI state directory, scoped
to the selected engagement and workspace. On Windows, bookmark listing,
saving, and removal are unavailable: the CLI cannot verify Windows ownership
and privacy from POSIX mode bits. Existing bookmark data is not read or changed.
The same refusal applies on other platforms if the process owner cannot be
determined. The incident inbox and timeline remain available without bookmarks.
The details remain in the retained
timeline, so an ID can still be bookmarked after its details are no longer
available locally. Reviewing or bookmarking an incident does not start a model
turn or change the sensor configuration.

## Evidence and limits

The proxy sees traffic routed through its listener; target log sources only
cover records the application exposes and the collector can read. Read sensor,
collector and monitor health before interpreting absent events. A rule match is
an investigation lead, not proof of exploitation or complete target coverage.
Cursors, event IDs, incident IDs and actual evidence preserve continuity.

The legacy `decepticon.tools.defense.blue_cell` replay tool imports AutoBot's
rule/tap modules on demand. It is a separate optional path; selecting the Blue
graph does not itself execute replay or populate detection edges. The broader
automatic attack/defend/verify loop remains a [planned direction](../offensive-vaccine.md).
The [2026-10-04 telemetry design](../archive/blue-cell-telemetry-20261004.md) is
historical source evidence, not current deployment qualification.
