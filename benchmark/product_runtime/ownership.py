from __future__ import annotations

from pathlib import Path, PurePosixPath
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator


class OwnershipError(ValueError):
    pass


OwnerRole = Literal["product", "controlled_external", "driver"]


class CgroupOwner(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    owner_id: str
    role: OwnerRole
    included: bool
    cgroup_path: str
    container_id: str | None = None

    @model_validator(mode="after")
    def absolute_cgroup(self) -> CgroupOwner:
        if not self.cgroup_path.startswith("/"):
            raise ValueError("cgroup_path must be absolute")
        return self


class ProcessOwner(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    owner_id: str
    role: OwnerRole
    included: bool
    cgroup_id: str
    pid: int = Field(gt=0)
    pid_start_ticks: int = Field(ge=0)


OwnerIdentity = ProcessOwner


class OwnershipInventory(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    cgroups: list[CgroupOwner]
    processes: list[ProcessOwner]

    @model_validator(mode="after")
    def complete_inventory(self) -> OwnershipInventory:
        validate_ownership(self)
        return self


def _is_ancestor(left: PurePosixPath, right: PurePosixPath) -> bool:
    return left == right or left in right.parents


def validate_ownership(ownership: OwnershipInventory) -> OwnershipInventory:
    cgroup_ids = [owner.owner_id for owner in ownership.cgroups]
    if len(cgroup_ids) != len(set(cgroup_ids)):
        raise OwnershipError("duplicate cgroup owner_id")
    process_ids = [owner.owner_id for owner in ownership.processes]
    if len(process_ids) != len(set(process_ids)):
        raise OwnershipError("duplicate process owner_id")

    cgroups = {owner.owner_id: owner for owner in ownership.cgroups}
    included_cgroups = [owner for owner in ownership.cgroups if owner.included]
    included_processes = [owner for owner in ownership.processes if owner.included]
    process_identities = [(owner.pid, owner.pid_start_ticks) for owner in included_processes]
    if len(process_identities) != len(set(process_identities)):
        raise OwnershipError("duplicate included process identity")
    for process in ownership.processes:
        cgroup = cgroups.get(process.cgroup_id)
        if cgroup is None:
            raise OwnershipError(f"process references unknown cgroup: {process.owner_id}")
        if process.included != cgroup.included:
            raise OwnershipError(f"process inclusion differs from cgroup: {process.owner_id}")
    for index, owner in enumerate(included_cgroups):
        left = PurePosixPath(owner.cgroup_path)
        for other in included_cgroups[index + 1 :]:
            right = PurePosixPath(other.cgroup_path)
            if _is_ancestor(left, right) or _is_ancestor(right, left):
                raise OwnershipError(
                    f"included cgroup overlap: {owner.owner_id} and {other.owner_id}"
                )
    return ownership


def _process_start_ticks(stat_text: str) -> int:
    closing = stat_text.rfind(")")
    if closing < 0:
        raise OwnershipError("malformed process stat")
    fields = stat_text[closing + 1 :].split()
    if len(fields) < 20:
        raise OwnershipError("malformed process stat")
    try:
        return int(fields[19])
    except ValueError as exc:
        raise OwnershipError("malformed process start time") from exc


def _unified_cgroup(cgroup_text: str) -> str:
    matches: list[str] = []
    for line in cgroup_text.splitlines():
        fields = line.split(":", 2)
        if len(fields) == 3 and fields[0] == "0" and fields[1] == "":
            matches.append(fields[2])
    if len(matches) != 1:
        raise OwnershipError("missing or ambiguous unified cgroup identity")
    return matches[0]


def validate_live_identity(
    owner: ProcessOwner,
    cgroup: CgroupOwner,
    *,
    proc_root: Path = Path("/proc"),
) -> None:
    if owner.cgroup_id != cgroup.owner_id:
        raise OwnershipError("process and cgroup identities do not match")
    process_root = proc_root / str(owner.pid)
    try:
        start_ticks = _process_start_ticks((process_root / "stat").read_text(encoding="utf-8"))
        cgroup_path = _unified_cgroup((process_root / "cgroup").read_text(encoding="utf-8"))
    except OSError as exc:
        raise OwnershipError(f"process identity is unavailable: {owner.owner_id}") from exc
    if start_ticks != owner.pid_start_ticks:
        raise OwnershipError(f"PID identity changed: {owner.owner_id}")
    expected = PurePosixPath(cgroup.cgroup_path)
    actual = PurePosixPath(cgroup_path)
    if actual != expected and expected not in actual.parents:
        raise OwnershipError(f"cgroup identity changed: {owner.owner_id}")


def capture_cgroup_ownership(
    *,
    container_id: str,
    pid: int,
    proc_root: Path = Path("/proc"),
) -> OwnershipInventory:
    if len(container_id) != 64 or any(
        character not in "0123456789abcdef" for character in container_id
    ):
        raise OwnershipError("container identity must be a full lowercase SHA256 id")
    if pid <= 0:
        raise OwnershipError("container init PID must be positive")
    process_root = proc_root / str(pid)
    try:
        start_ticks = _process_start_ticks((process_root / "stat").read_text(encoding="utf-8"))
        cgroup_path = _unified_cgroup((process_root / "cgroup").read_text(encoding="utf-8"))
    except OSError as exc:
        raise OwnershipError("container init identity is unavailable") from exc
    expected_scope = f"docker-{container_id}.scope"
    process_path = PurePosixPath(cgroup_path)
    scope_matches = [
        candidate
        for candidate in (process_path, *process_path.parents)
        if candidate.name == expected_scope
    ]
    if len(scope_matches) != 1:
        raise OwnershipError("container cgroup has no unique exact scope ancestor")
    owner_path = str(scope_matches[0])
    cgroup = CgroupOwner(
        owner_id="outer-engine",
        role="product",
        included=True,
        cgroup_path=owner_path,
        container_id=container_id,
    )
    process = ProcessOwner(
        owner_id="outer-engine-init",
        role="product",
        included=True,
        cgroup_id=cgroup.owner_id,
        pid=pid,
        pid_start_ticks=start_ticks,
    )
    return OwnershipInventory(cgroups=[cgroup], processes=[process])
