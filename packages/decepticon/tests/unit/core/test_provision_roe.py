"""Operator provisioning installs the reviewed scope the middleware enforces."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
import typer
from click import unstyle


def _invoke(workspace: Path, source: Path, *flags: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            "-m",
            "decepticon.provision_roe",
            "--workspace",
            str(workspace),
            "--file",
            str(source),
            *flags,
        ],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "DECEPTICON_SKIP_BOOT": "1"},
    )


def _windows_acl(path: Path) -> dict:
    result = subprocess.run(
        [
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            """
            $ErrorActionPreference = 'Stop'
            $acl = Get-Acl -LiteralPath $env:DECEPTICON_TEST_ACL_PATH
            $rules = @($acl.GetAccessRules($true, $true,
                [System.Security.Principal.SecurityIdentifier]) | ForEach-Object {
                @{
                    sid = $_.IdentityReference.Value
                    rights = [int]$_.FileSystemRights
                    type = $_.AccessControlType.ToString()
                    inherited = $_.IsInherited
                }
            })
            @{
                protected = $acl.AreAccessRulesProtected
                user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
                rules = $rules
            } | ConvertTo-Json -Depth 4 -Compress
            """,
        ],
        env={**os.environ, "DECEPTICON_TEST_ACL_PATH": str(path)},
        capture_output=True,
        text=True,
        check=False,
        timeout=15,
    )
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def _assert_private(path: Path) -> None:
    if os.name != "nt":
        assert path.stat().st_mode & 0o777 == 0o600
        return
    # Query the native DACL independently of the implementation. Windows
    # st_mode reports 0666 even when this ACL prevents other users reading.
    acl = _windows_acl(path)
    assert acl["protected"] is True, acl
    expected = {acl["user"], "S-1-5-18", "S-1-5-32-544"}
    assert {rule["sid"] for rule in acl["rules"]} == expected, acl
    assert len(acl["rules"]) == len(expected), acl
    for rule in acl["rules"]:
        assert rule["type"] == "Allow", acl
        assert rule["inherited"] is False, acl
        assert rule["rights"] == 0x1F01FF, acl  # FileSystemRights.FullControl


@pytest.fixture
def workspace(tmp_path: Path) -> Path:
    (tmp_path / "plan").mkdir()
    (tmp_path / "plan" / "conops.json").write_bytes(b'{"existing":"plan"}')
    return tmp_path


@pytest.fixture
def source(tmp_path: Path) -> Path:
    source = tmp_path / "authorized.json"
    source.write_text(
        json.dumps(
            {
                "engagement_name": "Existing engagement",
                "client": "Local operator",
                "start_date": "2026-10-17",
                "end_date": "2026-10-17",
                "engagement_type": "external",
                "testing_window": "09:00-17:00 UTC",
                "in_scope": [{"target": "127.0.0.1", "type": "ip-range"}],
                "authorization_reference": "Local fixture authorization",
                "machine_enforcement": {"mode": "enforce", "in_scope": ["127.0.0.1"]},
            }
        )
    )
    return source


def test_provisions_missing_roe_preserving_plans(workspace: Path, source: Path) -> None:
    # Given an existing plan and an operator-reviewed RoE.
    before = (workspace / "plan" / "conops.json").read_bytes()
    # When the operator explicitly confirms provisioning.
    result = _invoke(workspace, source, "--confirm")
    # Then the reviewed bytes are installed without altering plans.
    assert result.returncode == 0, result.stderr
    assert (workspace / "plan" / "roe.json").read_bytes() == source.read_bytes()
    assert (workspace / "plan" / "conops.json").read_bytes() == before
    assert not (workspace / ".red-approved").exists()
    _assert_private(workspace / "plan" / "roe.json")


@pytest.mark.parametrize(
    ("in_scope", "warned"),
    [
        (["*.corp.example", "10.0.0.0/8"], True),
        ([{"target": "*.corp.example", "type": "domain"}], True),
        (["app.corp.example", "10.0.0.0/8"], False),
    ],
)
def test_tells_the_operator_what_a_wildcard_misses(
    workspace: Path, source: Path, in_scope: list, warned: bool
) -> None:
    document = json.loads(source.read_text())
    document["machine_enforcement"]["in_scope"] = in_scope
    source.write_text(json.dumps(document))
    result = _invoke(workspace, source, "--confirm")
    assert result.returncode == 0, result.stderr
    assert ("Wildcards cover public addresses only" in result.stderr) is warned


def test_publishes_only_complete_private_bytes(workspace: Path, source: Path, monkeypatch) -> None:
    from decepticon import provision_roe

    destination = workspace / "plan" / "roe.json"
    link = os.link
    temporary_file = provision_roe.tempfile.NamedTemporaryFile
    staged_files = []

    def staging(*args, **kwargs):
        staged = temporary_file(*args, **kwargs)
        staged_files.append(staged)
        return staged

    def publish(staged, target):
        assert not destination.exists()
        # Read through the real staging handle: Windows delete-on-close
        # handles cannot be reopened with Python's ordinary read sharing.
        opened = staged_files[0]
        position = opened.tell()
        opened.seek(0)
        assert opened.read() == source.read_bytes()
        opened.seek(position)
        _assert_private(Path(staged))
        link(staged, target)

    monkeypatch.setattr(provision_roe.tempfile, "NamedTemporaryFile", staging)
    monkeypatch.setattr(provision_roe.os, "link", publish)
    provision_roe.main(workspace=workspace, file=source, confirm=True, schema=False)
    assert destination.read_bytes() == source.read_bytes()
    _assert_private(destination)
    assert not list((workspace / "plan").glob(".roe-*"))


def test_privacy_failure_never_writes_or_publishes(
    workspace: Path, source: Path, monkeypatch
) -> None:
    from decepticon import provision_roe

    def refuse(fd):
        assert os.fstat(fd).st_size == 0
        raise OSError("Local fixture ACL protection failure")

    monkeypatch.setattr(provision_roe, "protect_file", refuse)
    with pytest.raises(typer.BadParameter, match="ACL protection failure"):
        provision_roe.main(workspace=workspace, file=source, confirm=True, schema=False)
    assert not (workspace / "plan" / "roe.json").exists()
    assert not list((workspace / "plan").glob(".roe-*"))


def test_concurrent_publication_cannot_clobber_authorization(
    workspace: Path, source: Path, monkeypatch
) -> None:
    from decepticon import provision_roe

    destination = workspace / "plan" / "roe.json"
    link = os.link

    def racing_publication(staged, target):
        destination.write_bytes(b"authorization installed by another provisioner")
        link(staged, target)

    monkeypatch.setattr(provision_roe.os, "link", racing_publication)
    with pytest.raises(typer.BadParameter):
        provision_roe.main(workspace=workspace, file=source, confirm=True, schema=False)
    assert destination.read_bytes() == b"authorization installed by another provisioner"
    assert not list((workspace / "plan").glob(".roe-*"))


@pytest.mark.skipif(os.name != "nt", reason="Native Windows inheritance and DACL contract")
def test_windows_provision_removes_inherited_public_read(workspace: Path, source: Path) -> None:
    plan = workspace / "plan"
    result = subprocess.run(
        [
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            """
            $ErrorActionPreference = 'Stop'
            $path = $env:DECEPTICON_TEST_ACL_PATH
            $acl = Get-Acl -LiteralPath $path
            $everyone = [System.Security.Principal.SecurityIdentifier]::new('S-1-1-0')
            $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
                $everyone, 'Read', 'ObjectInherit', 'None', 'Allow')
            $acl.AddAccessRule($rule)
            Set-Acl -LiteralPath $path -AclObject $acl
            """,
        ],
        env={**os.environ, "DECEPTICON_TEST_ACL_PATH": str(plan)},
        capture_output=True,
        text=True,
        check=False,
        timeout=15,
    )
    assert result.returncode == 0, result.stderr
    probe = plan / "public-fixture"
    probe.write_bytes(b"synthetic inherited-permission fixture")
    assert any(
        rule["sid"] == "S-1-1-0" and rule["inherited"] for rule in _windows_acl(probe)["rules"]
    )
    provisioned = _invoke(workspace, source, "--confirm")
    assert provisioned.returncode == 0, provisioned.stderr
    assert (plan / "roe.json").read_bytes() == source.read_bytes()
    _assert_private(plan / "roe.json")


@pytest.mark.parametrize(
    "change", ["invalid-json", "missing-field", "blank-authorization", "empty-scope"]
)
def test_rejects_invalid_authorization_without_writing(
    workspace: Path, source: Path, change: str
) -> None:
    # Given an invalid or incomplete authorization document.
    payload = json.loads(source.read_text())
    if change == "missing-field":
        del payload["client"]
    if change == "blank-authorization":
        payload["authorization_reference"] = " "
    if change == "empty-scope":
        payload["in_scope"] = []
    source.write_text("{" if change == "invalid-json" else json.dumps(payload))
    # When provisioning is attempted.
    result = _invoke(workspace, source, "--confirm")
    # Then it fails without creating the protected document.
    assert result.returncode == 2, result.stderr
    assert not (workspace / "plan" / "roe.json").exists()


@pytest.mark.parametrize("flag", ["allow_cloud_metadata", "allow_sensitive_tlds"])
@pytest.mark.parametrize("value", [None, 0, 1, "false", [], {}])
@pytest.mark.parametrize("force_color", [False, True])
def test_rejects_non_boolean_permissions_without_writing(
    workspace: Path,
    source: Path,
    flag: str,
    value: object,
    force_color: bool,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    if force_color:
        monkeypatch.setenv("FORCE_COLOR", "1")
    else:
        monkeypatch.delenv("FORCE_COLOR", raising=False)
    payload = json.loads(source.read_text())
    payload["machine_enforcement"][flag] = value
    source.write_text(json.dumps(payload))
    result = _invoke(workspace, source, "--confirm")
    assert result.returncode == 2, result.stderr
    error_text = " ".join(unstyle(result.stderr).replace("│", " ").split())
    assert f"machine_enforcement.{flag} must be a JSON boolean" in error_text
    assert not (workspace / "plan" / "roe.json").exists()


@pytest.mark.parametrize("field", ["authorized_windows", "blackout_windows"])
@pytest.mark.parametrize(
    "windows",
    [
        None,
        [["2026-12-16T00:00:00", "2026-12-17T00:00:00"]],
        [["2026-12-16T00:00:00Z", "2026-12-17T00:00:00"]],
        [["2026-12-17T00:00:00Z", "2026-12-16T00:00:00Z"]],
        [["2026-12-16T00:00:00Z", "2026-12-16T00:00:00+00:00"]],
    ],
)
def test_invalid_time_windows_fail_operator_validation_without_writing(
    workspace: Path, source: Path, field: str, windows: object
) -> None:
    from decepticon.authorization import OperatorRoEError, validate_operator_roe

    document = json.loads(source.read_text())
    document["machine_enforcement"][field] = windows
    payload = json.dumps(document).encode()
    before = (workspace / "plan" / "conops.json").read_bytes()
    with pytest.raises(OperatorRoEError, match=rf"Invalid RoE: machine_enforcement\.{field}"):
        validate_operator_roe(payload)
    source.write_bytes(payload)
    result = _invoke(workspace, source, "--confirm")
    assert result.returncode == 2, result.stderr
    assert not (workspace / "plan" / "roe.json").exists()
    assert (workspace / "plan" / "conops.json").read_bytes() == before
    assert source.read_bytes() == payload


def test_offset_time_windows_preserve_operator_document(workspace: Path, source: Path) -> None:
    from decepticon.authorization import validate_operator_roe

    document = json.loads(source.read_text())
    document["machine_enforcement"]["authorized_windows"] = [
        ["2026-12-16T01:00:00+01:00", "2026-12-17T00:00:00Z"]
    ]
    payload = json.dumps(document).encode()
    source.write_bytes(payload)
    before = (workspace / "plan" / "conops.json").read_bytes()
    roe = validate_operator_roe(payload)
    assert roe.engagement_name == document["engagement_name"]
    result = _invoke(workspace, source, "--confirm")
    assert result.returncode == 0, result.stderr
    assert (workspace / "plan" / "roe.json").read_bytes() == payload
    assert (workspace / "plan" / "conops.json").read_bytes() == before
    assert source.read_bytes() == payload


def test_requires_operator_confirmation(workspace: Path, source: Path) -> None:
    # Given a valid source without operator confirmation.
    # When provisioning is attempted.
    result = _invoke(workspace, source)
    # Then there is no write.
    assert result.returncode == 2, result.stderr
    assert not (workspace / "plan" / "roe.json").exists()


def test_refuses_to_overwrite_existing_roe(workspace: Path, source: Path) -> None:
    # Given an already provisioned RoE.
    destination = workspace / "plan" / "roe.json"
    destination.write_bytes(b"existing authorization")
    # When another import is attempted.
    result = _invoke(workspace, source, "--confirm")
    # Then the existing authorization survives unchanged.
    assert result.returncode == 2, result.stderr
    assert destination.read_bytes() == b"existing authorization"


def test_refuses_dangling_roe_symlink(workspace: Path, source: Path) -> None:
    destination = workspace / "plan" / "roe.json"
    external = workspace / "must-not-be-created.json"
    destination.symlink_to(external)
    result = _invoke(workspace, source, "--confirm")
    assert result.returncode == 2, result.stderr
    assert destination.is_symlink()
    assert not external.exists()
    assert not list((workspace / "plan").glob(".roe-*"))


def test_refuses_symlinked_plan(workspace: Path, source: Path, tmp_path: Path) -> None:
    # Given a plan directory redirected outside the engagement.
    (workspace / "plan" / "conops.json").unlink()
    (workspace / "plan").rmdir()
    external = tmp_path / "external"
    external.mkdir()
    (workspace / "plan").symlink_to(external, target_is_directory=True)
    # When provisioning is attempted.
    result = _invoke(workspace, source, "--confirm")
    # Then it cannot install authorization in the redirected directory.
    assert result.returncode == 2, result.stderr
    assert not (external / "roe.json").exists()


def test_removed_approval_flag_is_rejected(workspace: Path, source: Path) -> None:
    # The approval marker is retired: creation and provisioning are the
    # authorization, and the middleware enforces the installed scope.
    result = _invoke(workspace, source, "--confirm", "--approve-red")
    assert result.returncode == 2
    assert "--approve-red" in result.stderr or "no such option" in result.stderr.lower()
    assert not (workspace / "plan" / "roe.json").exists()
