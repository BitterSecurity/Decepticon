from __future__ import annotations

import select
import subprocess
import threading
import time
import uuid
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Protocol

from pydantic import BaseModel, ConfigDict, Field

from benchmark.product_runtime.evidence import PhaseMetricRecord
from benchmark.product_runtime.metrics import (
    PHASE_METRICS,
    MetricValue,
    PhaseName,
    ResourceSample,
    counter_delta,
    elapsed_delta,
    peak_rss,
)
from benchmark.product_runtime.ownership import (
    OwnershipInventory,
    capture_cgroup_ownership,
    validate_live_identity,
)


class MeasurementError(RuntimeError):
    pass


class CgroupSnapshot(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    ts_monotonic_ns: int = Field(ge=0)
    cpu_usec: int = Field(ge=0)
    memory_bytes: int = Field(ge=0)


class TaggedSample(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    phase: PhaseName
    sample: CgroupSnapshot


class MeasurementProbe(Protocol):
    ownership: OwnershipInventory

    def snapshot(self) -> CgroupSnapshot: ...


class MemoryPeakWindow(Protocol):
    def finish(self) -> int: ...

    def close(self) -> None: ...


class MemoryPeakProbe(Protocol):
    def begin(self) -> MemoryPeakWindow: ...


_MEMORY_PEAK_SCRIPT = """set -eu
exec 3<>"$1"
printf 0 >&3
printf 'ready\\n'
IFS= read -r command
test "$command" = finish
exec dd if=/proc/self/fd/3 bs=64 count=1 status=none
"""


class DockerMemoryPeakWindow:
    def __init__(
        self,
        process: subprocess.Popen[str],
        *,
        docker: str,
        container_name: str,
        timeout: float,
    ) -> None:
        self._process = process
        self._docker = docker
        self._container_name = container_name
        self._timeout = timeout

    def _readline(self) -> str:
        stdout = self._process.stdout
        if stdout is None:
            raise MeasurementError("memory peak helper stdout is unavailable")
        readable, _, _ = select.select([stdout], [], [], self._timeout)
        if not readable:
            raise MeasurementError("memory peak helper timed out")
        line = stdout.readline()
        if not line:
            stderr = self._process.stderr
            return_code = self._process.poll()
            detail = "helper closed stdout while still running"
            if return_code is not None and stderr is not None:
                detail = stderr.read().strip()
            raise MeasurementError(f"memory peak helper exited early: {detail}")
        return line.strip()

    def ready(self) -> None:
        if self._readline() != "ready":
            raise MeasurementError("memory peak helper did not confirm reset")

    def finish(self) -> int:
        stdin = self._process.stdin
        if stdin is None:
            raise MeasurementError("memory peak helper stdin is unavailable")
        stdin.write("finish\n")
        stdin.flush()
        value_text = self._readline()
        try:
            value = int(value_text)
        except ValueError as exc:
            raise MeasurementError("memory peak helper returned a non-integer") from exc
        if value < 0:
            raise MeasurementError("memory peak helper returned a negative value")
        try:
            return_code = self._process.wait(timeout=self._timeout)
        except subprocess.TimeoutExpired as exc:
            raise MeasurementError("memory peak helper did not exit") from exc
        if return_code != 0:
            raise MeasurementError(f"memory peak helper exited with {return_code}")
        return value

    def close(self) -> None:
        if self._process.poll() is None:
            stdin = self._process.stdin
            if stdin is not None:
                try:
                    stdin.write("cancel\n")
                    stdin.flush()
                except BrokenPipeError:
                    pass
            try:
                self._process.wait(timeout=self._timeout)
            except subprocess.TimeoutExpired:
                self._process.terminate()
                try:
                    self._process.wait(timeout=self._timeout)
                except subprocess.TimeoutExpired:
                    self._process.kill()
                    self._process.wait(timeout=self._timeout)
        for stream in (self._process.stdin, self._process.stdout, self._process.stderr):
            if stream is not None:
                stream.close()
        try:
            subprocess.run(
                [self._docker, "rm", "--force", self._container_name],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=self._timeout,
                check=False,
            )
            absence = subprocess.run(
                [
                    self._docker,
                    "ps",
                    "--all",
                    "--quiet",
                    "--filter",
                    f"name=^/{self._container_name}$",
                ],
                capture_output=True,
                text=True,
                timeout=self._timeout,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise MeasurementError("memory peak helper cleanup check failed") from exc
        if absence.returncode != 0 or absence.stdout.strip():
            raise MeasurementError("memory peak helper cleanup was not confirmed")


class DockerMemoryPeakProbe:
    def __init__(
        self,
        *,
        docker: str,
        owner_container_id: str,
        cgroup_path: str,
        helper_image: str,
        timeout: float = 5,
    ) -> None:
        if (
            not docker
            or not owner_container_id
            or not cgroup_path.startswith("/")
            or not helper_image
        ):
            raise MeasurementError("memory peak helper identity is invalid")
        self._docker = docker
        self._owner_container_id = owner_container_id
        self._cgroup_path = cgroup_path
        self._helper_image = helper_image
        self._timeout = timeout

    def begin(self) -> DockerMemoryPeakWindow:
        container_name = (
            f"decepticon-stage0-peak-{self._owner_container_id[:12]}-{uuid.uuid4().hex[:8]}"
        )
        command = [
            self._docker,
            "run",
            "--rm",
            "--privileged",
            "--cgroupns=host",
            "--interactive",
            "--name",
            container_name,
            "--label",
            f"decepticon.stage0.measurement={self._owner_container_id}",
            self._helper_image,
            "sh",
            "-eu",
            "-c",
            _MEMORY_PEAK_SCRIPT,
            "stage0-memory-peak",
            f"/sys/fs/cgroup/{self._cgroup_path.removeprefix('/')}/memory.peak",
        ]
        process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        window = DockerMemoryPeakWindow(
            process,
            docker=self._docker,
            container_name=container_name,
            timeout=self._timeout,
        )
        try:
            window.ready()
        except BaseException:
            window.close()
            raise
        return window


class CgroupProbe:
    def __init__(
        self,
        *,
        ownership: OwnershipInventory,
        proc_root: Path,
        cgroup_root: Path,
    ) -> None:
        included_cgroups = [owner for owner in ownership.cgroups if owner.included]
        included_processes = [owner for owner in ownership.processes if owner.included]
        if len(included_cgroups) != 1 or len(included_processes) != 1:
            raise MeasurementError("outer measurement requires exactly one included owner")
        self.ownership = ownership
        self._owner = included_cgroups[0]
        self._process = included_processes[0]
        self._proc_root = proc_root
        self._control_root = cgroup_root / self._owner.cgroup_path.removeprefix("/")
        if not self._control_root.is_dir():
            raise MeasurementError("outer cgroup control path is unavailable")

    @classmethod
    def discover(
        cls,
        *,
        container_id: str,
        pid: int,
        proc_root: Path = Path("/proc"),
        cgroup_root: Path = Path("/sys/fs/cgroup"),
    ) -> CgroupProbe:
        try:
            ownership = capture_cgroup_ownership(
                container_id=container_id,
                pid=pid,
                proc_root=proc_root,
            )
            return cls(
                ownership=ownership,
                proc_root=proc_root,
                cgroup_root=cgroup_root,
            )
        except (OSError, ValueError) as exc:
            raise MeasurementError(f"outer cgroup discovery failed: {exc}") from exc

    @staticmethod
    def _cpu_usage(text: str) -> int:
        values = [
            fields[1]
            for line in text.splitlines()
            if len(fields := line.split()) == 2 and fields[0] == "usage_usec"
        ]
        if len(values) != 1:
            raise MeasurementError("cgroup cpu.stat has no unique usage_usec")
        try:
            value = int(values[0])
        except ValueError as exc:
            raise MeasurementError("cgroup usage_usec is not an integer") from exc
        if value < 0:
            raise MeasurementError("cgroup usage_usec is negative")
        return value

    def snapshot(self) -> CgroupSnapshot:
        try:
            validate_live_identity(self._process, self._owner, proc_root=self._proc_root)
            cpu_usec = self._cpu_usage(
                (self._control_root / "cpu.stat").read_text(encoding="utf-8")
            )
            memory_bytes = int(
                (self._control_root / "memory.current").read_text(encoding="utf-8").strip()
            )
        except (OSError, ValueError) as exc:
            raise MeasurementError(
                f"outer cgroup identity changed or became unreadable: {exc}"
            ) from exc
        if memory_bytes < 0:
            raise MeasurementError("cgroup memory.current is negative")
        return CgroupSnapshot(
            ts_monotonic_ns=time.monotonic_ns(),
            cpu_usec=cpu_usec,
            memory_bytes=memory_bytes,
        )


def _valid(unit: str, value: int) -> MetricValue:
    return MetricValue(status="valid", unit=unit, value=value, reason_code=None)


class PhaseMeasurementSession:
    def __init__(
        self,
        *,
        probe: MeasurementProbe,
        peak_probe: MemoryPeakProbe | None = None,
        disk_bytes: Callable[[], int],
        sample_interval_ms: int,
        maximum_sample_gap_ms: int,
    ) -> None:
        if sample_interval_ms <= 0 or sample_interval_ms > 100:
            raise MeasurementError("sample interval must be within 1..100 ms")
        if maximum_sample_gap_ms < sample_interval_ms:
            raise MeasurementError("maximum sample gap must cover the sample interval")
        included = [owner.owner_id for owner in probe.ownership.cgroups if owner.included]
        if len(included) != 1:
            raise MeasurementError("measurement requires one included cgroup")
        self.probe = probe
        self._peak_probe = peak_probe
        self.ownership = probe.ownership
        self._owner_id = included[0]
        self._disk_bytes = disk_bytes
        self._interval_seconds = sample_interval_ms / 1000
        self._maximum_gap_ns = maximum_sample_gap_ms * 1_000_000
        self._records: list[PhaseMetricRecord] = []
        self._samples: list[TaggedSample] = []
        self._events: list[dict[str, int | str]] = []
        self._installed_bytes: int | None = None
        self._active_phase: PhaseName | None = None
        self._maximum_observed_gaps: dict[PhaseName, int] = {}

    @property
    def samples(self) -> tuple[TaggedSample, ...]:
        return tuple(self._samples)

    @property
    def events(self) -> tuple[dict[str, int | str], ...]:
        return tuple(self._events)

    @property
    def next_phase(self) -> PhaseName | None:
        phases = list(PHASE_METRICS)
        return phases[len(self._records)] if len(self._records) < len(phases) else None

    def capture_installed_bytes(self) -> None:
        if self._active_phase is not None or self._records or self._installed_bytes is not None:
            raise MeasurementError("installed bytes must be captured once before startup")
        value = self._disk_bytes()
        if value < 0:
            raise MeasurementError("installed bytes cannot be negative")
        self._installed_bytes = value
        self._events.append(
            {
                "phase": "startup",
                "event": "installed_bytes",
                "ts_monotonic_ns": time.monotonic_ns(),
                "value": value,
            }
        )

    @contextmanager
    def phase(self, phase: PhaseName) -> Iterator[None]:
        if self._active_phase is not None:
            raise MeasurementError("measurement phases cannot overlap")
        expected = self.next_phase
        if expected is None:
            raise MeasurementError("all measurement phases are already complete")
        if phase != expected:
            raise MeasurementError(f"expected {expected} phase, got {phase}")

        self._active_phase = phase
        peak_window: MemoryPeakWindow | None = None
        try:
            if self._peak_probe is not None:
                peak_window = self._peak_probe.begin()
            start = self.probe.snapshot()
        except BaseException:
            self._active_phase = None
            if peak_window is not None:
                peak_window.close()
            raise
        phase_samples = [start]
        self._events.append(
            {"phase": phase, "event": "begin", "ts_monotonic_ns": start.ts_monotonic_ns}
        )
        stop = threading.Event()
        sample_error: list[BaseException] = []

        def sample_until_stopped(initial_offset: float) -> None:
            deadline = time.monotonic() + initial_offset
            while not stop.wait(max(0.0, deadline - time.monotonic())):
                try:
                    sample = self.probe.snapshot()
                    phase_samples.append(sample)
                    deadline += self._interval_seconds
                except BaseException as exc:
                    sample_error.append(exc)
                    stop.set()

        samplers = [
            threading.Thread(
                target=sample_until_stopped,
                args=(offset,),
                name=f"stage0-{phase}-sampler-{index}",
                daemon=True,
            )
            for index, offset in enumerate(
                (self._interval_seconds / 2, self._interval_seconds), start=1
            )
        ]
        for sampler in samplers:
            sampler.start()
        body_error: BaseException | None = None
        try:
            yield
        except BaseException as exc:
            body_error = exc
            raise
        finally:
            try:
                stop.set()
                for sampler in samplers:
                    sampler.join(timeout=max(1.0, self._interval_seconds * 4))
                self._active_phase = None
                if any(sampler.is_alive() for sampler in samplers) and body_error is None:
                    raise MeasurementError(f"{phase} sampler did not stop")
                if sample_error and body_error is None:
                    raise MeasurementError(
                        f"{phase} sampling failed: {sample_error[0]}"
                    ) from sample_error[0]
                if body_error is None:
                    peak_memory_bytes = peak_window.finish() if peak_window is not None else None
                    end = self.probe.snapshot()
                    phase_samples.append(end)
                    phase_samples.sort(key=lambda sample: sample.ts_monotonic_ns)
                    self._samples.extend(
                        TaggedSample(phase=phase, sample=sample) for sample in phase_samples
                    )
                    disk_bytes = self._disk_bytes()
                    if disk_bytes < 0:
                        raise MeasurementError("runtime disk bytes cannot be negative")
                    self._events.append(
                        {
                            "phase": phase,
                            "event": "end",
                            "ts_monotonic_ns": end.ts_monotonic_ns,
                        }
                    )
                    self._records.append(
                        self._phase_record(
                            phase=phase,
                            start=start,
                            end=end,
                            samples=phase_samples,
                            disk_bytes=disk_bytes,
                            peak_memory_bytes=peak_memory_bytes,
                        )
                    )
            finally:
                if peak_window is not None:
                    peak_window.close()

    def _phase_record(
        self,
        *,
        phase: PhaseName,
        start: CgroupSnapshot,
        end: CgroupSnapshot,
        samples: list[CgroupSnapshot],
        disk_bytes: int,
        peak_memory_bytes: int | None,
    ) -> PhaseMetricRecord:
        resource_samples = [
            ResourceSample(
                ts_monotonic_ns=sample.ts_monotonic_ns,
                rss_bytes={self._owner_id: sample.memory_bytes},
            )
            for sample in samples
        ]
        self._maximum_observed_gaps[phase] = max(
            (
                current.ts_monotonic_ns - previous.ts_monotonic_ns
                for previous, current in zip(samples, samples[1:], strict=False)
            ),
            default=0,
        )
        memory = (
            _valid("bytes", peak_memory_bytes)
            if peak_memory_bytes is not None
            else peak_rss(
                resource_samples,
                expected_owners={self._owner_id},
                maximum_gap_ns=self._maximum_gap_ns,
            )
        )
        cpu = counter_delta(start.cpu_usec, end.cpu_usec, unit="usec")
        elapsed = elapsed_delta(start.ts_monotonic_ns, end.ts_monotonic_ns)
        metrics: dict[str, MetricValue]
        if phase == "idle":
            metrics = {
                "idle_cpu_usec": cpu,
                "idle_rss_bytes": memory,
                "runtime_disk_bytes": _valid("bytes", disk_bytes),
                "elapsed_ns": elapsed,
            }
        else:
            metrics = {
                "cpu_usec": cpu,
                "peak_rss_bytes": memory,
                "runtime_disk_bytes": _valid("bytes", disk_bytes),
                "elapsed_ns": elapsed,
            }
            if phase == "startup":
                installed = self._installed_bytes
                metrics["installed_bytes"] = (
                    _valid("bytes", installed)
                    if installed is not None
                    else MetricValue(
                        status="invalid",
                        unit="bytes",
                        value=None,
                        reason_code="missing_installed_bytes",
                    )
                )
        return PhaseMetricRecord(phase=phase, metrics=metrics)

    def finish(self) -> list[PhaseMetricRecord]:
        if self._active_phase is not None:
            raise MeasurementError("cannot finish during an active phase")
        phases = [record.phase for record in self._records]
        if phases != list(PHASE_METRICS):
            missing = list(PHASE_METRICS)[len(phases) :]
            raise MeasurementError(f"missing phases: {', '.join(missing)}")
        invalid = [
            (
                f"{record.phase}.{name}:{metric.reason_code}"
                + (
                    f"(max_gap_ns={self._maximum_observed_gaps[record.phase]},"
                    f"allowed_ns={self._maximum_gap_ns})"
                    if metric.reason_code == "sample_gap"
                    else ""
                )
            )
            for record in self._records
            for name, metric in record.metrics.items()
            if metric.status != "valid"
        ]
        if invalid:
            raise MeasurementError("invalid phase metrics: " + ", ".join(invalid))
        return list(self._records)
