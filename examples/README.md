# Decepticon examples

## Python SDK / library examples

Runnable examples for using Decepticon as a Python library. Each module
exposes `build_agent()` and uses a fake chat model, so no API key or
network access is needed.

| Example | What it shows |
|---|---|
| [`library/prebuilt_agent.py`](library/prebuilt_agent.py) | Build the default OSS Recon agent with `create_recon_agent()`. |
| [`library/factory_override.py`](library/factory_override.py) | Override Soundwave's prompt, tool list, and recursion limit. |
| [`library/plugin_bundle.py`](library/plugin_bundle.py) | Declare a `PluginBundle` with an additive tool and prompt patch. |

Run an example from the repository root:

```bash
uv run python examples/library/prebuilt_agent.py
```

See [`docs/library-usage.md`](../docs/library-usage.md) for the full library
guide.

## Blue sensor

The local blue sensor stack moved to the defensive sibling project
[BitterSecurity/AutoBot](https://github.com/BitterSecurity/AutoBot)
(`examples/local-sensor` there) — see the AutoBot repository for the sensor,
compose overlays and the blue-only agent runtime.

Decepticon's `/blue` CLI surfaces consume a running AutoBot sensor stack (or
an in-process one when the `decepticon[blue]` extra installs the AutoBot
package).
