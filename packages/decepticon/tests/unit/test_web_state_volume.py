"""Web drafts/cursors must survive replacement without crossing installations."""

from pathlib import Path

import pytest
import yaml

REPO = Path(__file__).resolve().parents[4]


def test_web_client_state_uses_a_private_project_scoped_volume():
    compose = yaml.safe_load((REPO / "docker-compose.yml").read_text())
    mounts = compose["services"]["web"]["volumes"]
    _check_state_volume(mounts, compose["volumes"])


def _check_state_volume(mounts, volumes):
    target = "/var/lib/decepticon-web"
    state = []
    for mount in mounts:
        if isinstance(mount, dict):
            if mount["target"] == target:
                assert mount["type"] == "volume", "Client state must use a named volume"
                state.append(mount.get("source"))
        else:
            parts = mount.split(":")
            if (parts[1] if len(parts) > 1 else parts[0]) == target:
                state.append(parts[0] if len(parts) > 1 else None)
    assert len(state) == 1, "Web CLI state must survive container replacement"
    source = state[0]
    assert source in volumes, "Client state must use a declared named volume"
    volume = volumes[source] or {}
    assert not volume.get("external") and "name" not in volume, (
        "Independent installations must not share operator drafts or notification cursors"
    )


def test_long_form_web_state_still_requires_one_private_named_volume():
    mount = {"type": "volume", "source": "state", "target": "/var/lib/decepticon-web"}
    _check_state_volume([mount], {"state": None})
    for config in ({"external": True}, {"name": "shared"}):
        with pytest.raises(AssertionError, match="Independent installations"):
            _check_state_volume([mount], {"state": config})
    with pytest.raises(AssertionError, match="named volume"):
        _check_state_volume([dict(mount, type="bind")], {"state": None})
    with pytest.raises(AssertionError, match="survive"):
        _check_state_volume([mount, "state:/var/lib/decepticon-web:rw"], {"state": None})
