"""Decepticon — AI-powered autonomous red team testing framework."""

import os as _os
from importlib.metadata import PackageNotFoundError
from importlib.metadata import version as _version

# Refreshed from VERSION by scripts/maintenance/dev_versions.py.
_DEV_VERSION = "3.0.0-dev"

try:
    __version__ = _version("decepticon")
    if __version__ == "0.0.0":
        __version__ = _DEV_VERSION
    elif __version__.endswith(".dev0"):
        __version__ = __version__[: -len(".dev0")] + "-dev"
except PackageNotFoundError:
    __version__ = _DEV_VERSION

__package_name__ = "decepticon"

# Legacy ``decepticon.sandbox_*`` imports resolve to ``decepticon_sandbox``.
from decepticon import _sandbox_aliases as _sandbox_aliases  # noqa: E402

_sandbox_aliases.install()

# Phase 2 framework boot — register OSS roles with RoleRegistry and
# materialize the PluginRegistry singleton. Legacy re-export modules work
# independently and warn when a deprecated attribute is actually imported.
#
# The sandbox runtime lives in the separate ``decepticon_sandbox`` package
# and never imports this one. DECEPTICON_SKIP_BOOT=1 remains an explicit
# opt-out for embedders that need the package without the registries.
if not _os.environ.get("DECEPTICON_SKIP_BOOT"):
    from decepticon import _boot

    _boot.run()
