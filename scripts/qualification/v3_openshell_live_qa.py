"""Disposable OpenShell 0.1.15 gateway, supervisor, and sandbox admission probe.

This is a QA-branch probe, not a product test or an authorized target scan.
"""

from __future__ import annotations

import json
import os
import uuid
from pathlib import Path

from openshell import SandboxClient, TlsConfig
from openshell._proto import openshell_pb2 as pb


def main() -> None:
    data = Path(os.environ["OPENSHELL_DATA_DIR"])
    source = os.environ["GITHUB_SHA"]
    image = os.environ.get("OPENSHELL_TEST_IMAGE", "alpine:3.20")
    client = SandboxClient(
        "127.0.0.1:8080",
        timeout=30,
        tls=TlsConfig(
            data / "tls/ca.crt",
            data / "tls/client/tls.crt",
            data / "tls/client/tls.key",
        ),
    )
    name = "dcpt-liveqa-" + uuid.uuid4().hex[:10]
    created = False
    report = {
        "source_sha": source,
        "gateway_and_supervisor": "0.1.15",
        "sandbox_image": image,
        "created": False,
        "ready": False,
        "exec": False,
        "deleted": False,
    }
    try:
        spec = pb.SandboxSpec()
        spec.template.image = image
        spec.policy.version = 1
        spec.policy.filesystem.include_workdir = True
        spec.policy.filesystem.read_only.extend(
            ["/bin", "/usr", "/lib", "/etc", "/proc", "/dev/urandom", "/dev/random"]
        )
        spec.policy.filesystem.read_write.extend(
            ["/workspace", "/tmp", "/run", "/dev/null", "/dev/pts"]
        )
        spec.policy.landlock.compatibility = "hard_requirement"
        spec.policy.process.run_as_user = "1500"
        spec.policy.process.run_as_group = "1500"
        client.create(workspace="default", name=name, spec=spec)
        created = report["created"] = True
        ready = client.wait_ready(name, workspace="default", timeout_seconds=120)
        if ready.current_policy_version < 1:
            raise RuntimeError("ready sandbox did not report the admitted policy")
        report["ready"] = True
        session = client.get_session(name, workspace="default")
        result = session.exec(
            ["/bin/sh", "-c", "printf openshell-liveqa-ready"],
            timeout_seconds=20,
            no_login_shell=True,
        )
        if result.exit_code != 0 or result.stdout != "openshell-liveqa-ready":
            raise RuntimeError(
                f"sandbox exec failed: exit={result.exit_code}, stderr={result.stderr[:300]!r}"
            )
        report["exec"] = True
    finally:
        if created:
            client.delete(name, workspace="default", allow_missing=True)
            client.wait_deleted(name, workspace="default", timeout_seconds=45)
            report["deleted"] = True
        client.close()
        Path(os.environ["RUNNER_TEMP"], "openshell-liveqa-report.json").write_text(
            json.dumps(report, sort_keys=True) + "\n", encoding="utf-8"
        )
    if not all(report[key] for key in ("created", "ready", "exec", "deleted")):
        raise RuntimeError("OpenShell live QA did not complete")
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
