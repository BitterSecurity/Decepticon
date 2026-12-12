"""Fail when the workspace installs vulnerable upstream orjson."""

from importlib import metadata

import meteorjson
import orjson


if orjson is not meteorjson:
    raise SystemExit("orjson imports did not resolve to meteorjson")

try:
    installed = metadata.version("orjson")
except metadata.PackageNotFoundError:
    pass
else:
    raise SystemExit(f"vulnerable upstream orjson distribution is installed: {installed}")

payload = {"json_backend": "meteorjson", "ok": True}
if orjson.loads(orjson.dumps(payload)) != payload:
    raise SystemExit("meteorjson orjson-compatibility smoke test failed")
