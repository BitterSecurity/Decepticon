from __future__ import annotations

import os
import statistics
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator


class ComparisonError(ValueError):
    pass


class MetricValue(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    status: Literal["valid", "invalid"]
    unit: str
    value: int | float | None
    reason_code: str | None

    @model_validator(mode="after")
    def value_matches_status(self) -> MetricValue:
        if self.status == "valid" and (self.value is None or self.reason_code is not None):
            raise ValueError("valid metric requires value and no reason_code")
        if self.status == "invalid" and (self.value is not None or self.reason_code is None):
            raise ValueError("invalid metric requires reason_code and no value")
        return self


class ResourceSample(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    ts_monotonic_ns: int = Field(ge=0)
    rss_bytes: dict[str, int]

    @model_validator(mode="after")
    def nonnegative_rss(self) -> ResourceSample:
        if any(value < 0 for value in self.rss_bytes.values()):
            raise ValueError("RSS values must be nonnegative")
        return self


PhaseName = Literal[
    "startup",
    "idle",
    "existing_data_read",
    "representative_task",
    "interrupt_resume",
    "mcp_resumer_smoke",
    "shutdown",
]

PHASE_METRICS: dict[PhaseName, frozenset[str]] = {
    "startup": frozenset(
        {
            "cpu_usec",
            "peak_rss_bytes",
            "runtime_disk_bytes",
            "installed_bytes",
            "elapsed_ns",
        }
    ),
    "idle": frozenset({"idle_cpu_usec", "idle_rss_bytes", "runtime_disk_bytes", "elapsed_ns"}),
    "existing_data_read": frozenset(
        {"cpu_usec", "peak_rss_bytes", "runtime_disk_bytes", "elapsed_ns"}
    ),
    "representative_task": frozenset(
        {"cpu_usec", "peak_rss_bytes", "runtime_disk_bytes", "elapsed_ns"}
    ),
    "interrupt_resume": frozenset(
        {"cpu_usec", "peak_rss_bytes", "runtime_disk_bytes", "elapsed_ns"}
    ),
    "mcp_resumer_smoke": frozenset(
        {"cpu_usec", "peak_rss_bytes", "runtime_disk_bytes", "elapsed_ns"}
    ),
    "shutdown": frozenset({"cpu_usec", "peak_rss_bytes", "runtime_disk_bytes", "elapsed_ns"}),
}


class NoiseBound(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    absolute: int = Field(ge=0)
    percent: float = Field(ge=0)


class PairObservation(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    pair_index: int = Field(ge=1, le=10)
    order: Literal["A,B", "B,A"]
    baseline: dict[PhaseName, dict[str, int]]
    candidate: dict[PhaseName, dict[str, int]]
    idle_noise_bounds: dict[Literal["idle_cpu_usec", "idle_rss_bytes"], NoiseBound]

    @model_validator(mode="after")
    def same_metric_set(self) -> PairObservation:
        required_phases = set(PHASE_METRICS)
        if set(self.baseline) != required_phases or set(self.candidate) != required_phases:
            raise ValueError("comparison must contain every measured phase exactly once")
        for phase, expected_metrics in PHASE_METRICS.items():
            if set(self.baseline[phase]) != expected_metrics:
                raise ValueError(f"baseline phase has wrong metrics: {phase}")
            if set(self.candidate[phase]) != expected_metrics:
                raise ValueError(f"candidate phase has wrong metrics: {phase}")
            values = (*self.baseline[phase].values(), *self.candidate[phase].values())
            if any(value < 0 for value in values):
                raise ValueError("comparison metrics must be nonnegative")
        if set(self.idle_noise_bounds) != {"idle_cpu_usec", "idle_rss_bytes"}:
            raise ValueError("comparison requires measured bounds for both idle metrics")
        return self


def _valid(unit: str, value: int | float) -> MetricValue:
    return MetricValue(status="valid", unit=unit, value=value, reason_code=None)


def _invalid(unit: str, reason_code: str) -> MetricValue:
    return MetricValue(status="invalid", unit=unit, value=None, reason_code=reason_code)


def counter_delta(start: int | None, end: int | None, *, unit: str) -> MetricValue:
    if start is None or end is None:
        return _invalid(unit, "missing_counter")
    if end < start:
        return _invalid(unit, "counter_reset")
    return _valid(unit, end - start)


def elapsed_delta(start_ns: int | None, end_ns: int | None) -> MetricValue:
    if start_ns is None or end_ns is None:
        return _invalid("ns", "missing_boundary")
    if end_ns < start_ns:
        return _invalid("ns", "non_monotonic_boundary")
    return _valid("ns", end_ns - start_ns)


def peak_rss(
    samples: list[ResourceSample],
    *,
    expected_owners: set[str],
    maximum_gap_ns: int,
) -> MetricValue:
    if not samples:
        return _invalid("bytes", "no_samples")
    previous = samples[0].ts_monotonic_ns
    peak = 0
    for index, sample in enumerate(samples):
        if index and sample.ts_monotonic_ns - previous > maximum_gap_ns:
            return _invalid("bytes", "sample_gap")
        if index and sample.ts_monotonic_ns <= previous:
            return _invalid("bytes", "non_monotonic_sample")
        owners = set(sample.rss_bytes)
        if owners != expected_owners:
            reason = "missing_owner" if expected_owners - owners else "unexpected_owner"
            return _invalid("bytes", reason)
        peak = max(peak, sum(sample.rss_bytes.values()))
        previous = sample.ts_monotonic_ns
    return _valid("bytes", peak)


def allocated_bytes(roots: list[Path]) -> MetricValue:
    seen: set[tuple[int, int]] = set()
    total = 0
    try:
        for root in roots:
            if not root.exists() or root.is_symlink():
                return _invalid("bytes", "missing_or_symlink_root")
            files = [root] if root.is_file() else [path for path in root.rglob("*")]
            for path in files:
                if path.is_symlink() or not path.is_file():
                    continue
                stat = path.stat(follow_symlinks=False)
                identity = (stat.st_dev, stat.st_ino)
                if identity in seen:
                    continue
                seen.add(identity)
                total += stat.st_blocks * 512
    except (OSError, PermissionError):
        return _invalid("bytes", "filesystem_unreadable")
    return _valid("bytes", total)


def resident_bytes(pid: int) -> int:
    fields = Path(f"/proc/{pid}/statm").read_text(encoding="utf-8").split()
    if len(fields) < 2:
        raise ValueError(f"invalid statm for pid {pid}")
    return int(fields[1]) * os.sysconf("SC_PAGE_SIZE")


def _iqr(values: list[float]) -> float:
    ordered = sorted(values)
    midpoint = len(ordered) // 2
    lower = ordered[:midpoint]
    upper = ordered[-midpoint:]
    return float(statistics.median(upper) - statistics.median(lower))


def evaluate_comparison(pairs: list[PairObservation]) -> dict[str, Any]:
    pairs = [PairObservation.model_validate(pair.model_dump()) for pair in pairs]
    if len(pairs) != 10 or [pair.pair_index for pair in pairs] != list(range(1, 11)):
        raise ComparisonError("comparison requires exactly ten pairs numbered 1..10")
    for pair in pairs:
        expected = "A,B" if pair.pair_index % 2 else "B,A"
        if pair.order != expected:
            raise ComparisonError("comparison order must alternate A,B then B,A")

    first_bounds = pairs[0].idle_noise_bounds
    if any(pair.idle_noise_bounds != first_bounds for pair in pairs):
        raise ComparisonError("idle noise bounds must be frozen across every pair")

    flattened: list[tuple[dict[str, int], dict[str, int]]] = []
    for pair in pairs:
        baseline = {
            f"{phase}.{name}": value
            for phase, phase_metrics in pair.baseline.items()
            for name, value in phase_metrics.items()
        }
        candidate = {
            f"{phase}.{name}": value
            for phase, phase_metrics in pair.candidate.items()
            for name, value in phase_metrics.items()
        }
        flattened.append((baseline, candidate))
    metric_names = set(flattened[0][0])

    metrics: dict[str, dict[str, object]] = {}
    inconclusive = False
    failed = False
    for name in sorted(metric_names):
        deltas: list[float] = []
        percents: list[float] = []
        baseline_has_zero = False
        for baseline_metrics, candidate_metrics in flattened:
            baseline = baseline_metrics[name]
            candidate = candidate_metrics[name]
            deltas.append(float(candidate - baseline))
            if baseline == 0:
                baseline_has_zero = True
            else:
                percents.append((candidate - baseline) / baseline * 100)
        improved = sum(delta < 0 for delta in deltas)
        median_delta = float(statistics.median(deltas))
        spread = _iqr(deltas)
        stable_improvement = improved >= 8 and abs(median_delta) > spread
        median_percent = float(statistics.median(percents)) if percents else None
        metrics[name] = {
            "status": "evaluated",
            "deltas": deltas,
            "improved_pairs": improved,
            "median_delta": median_delta,
            "iqr": spread,
            "median_percent": median_percent,
            "stable_improvement": stable_improvement,
        }
        phase, metric_name = name.split(".", 1)
        if phase == "idle" and metric_name in first_bounds:
            bound = first_bounds[metric_name]
            metrics[name]["regression_noise_bound_percent"] = bound.percent
            metrics[name]["regression_noise_bound_absolute"] = bound.absolute
            if baseline_has_zero:
                metrics[name]["noise_bound_source"] = "measured_absolute"
                if median_delta > bound.absolute:
                    failed = True
            else:
                metrics[name]["noise_bound_source"] = "measured_percent"
                if median_percent is not None and median_percent > bound.percent:
                    failed = True
        elif name in {
            "representative_task.cpu_usec",
            "representative_task.peak_rss_bytes",
        }:
            if not stable_improvement:
                inconclusive = True
            if median_percent is None or median_percent > -5:
                failed = True
        elif name == "startup.installed_bytes":
            if not stable_improvement:
                inconclusive = True
            if median_percent is None or median_percent > -5:
                failed = True
        elif baseline_has_zero:
            if median_delta > 0:
                failed = True
        elif median_percent is not None and median_percent > 5:
            failed = True

    status = "fail" if failed else "inconclusive" if inconclusive else "pass"
    return {"status": status, "pair_count": len(pairs), "metrics": metrics}
