"""Enforce WORKFLOW contracts against the existing OPPLAN objective lifecycle."""

from collections.abc import Callable, Mapping, Sequence
from pathlib import PurePosixPath

from decepticon.workflows import WorkflowSnapshot, WorkflowStage
from decepticon_core.types.engagement import (
    PREREQUISITE_BOUND_OBJECTIVE_STATUSES,
    Objective,
    ObjectiveStatus,
    PlanFact,
)

ArtifactCheck = Callable[[list[str]], str | None]


def _leaves(objectives: Sequence[Objective]) -> tuple[Objective, ...]:
    parents = {objective.parent_id for objective in objectives}
    return tuple(objective for objective in objectives if objective.id not in parents)


def validate_workflow_bindings(
    snapshot: WorkflowSnapshot, objectives: Sequence[Objective]
) -> str | None:
    """Every executable leaf names a registered stage and its declared specialist."""
    stages = {stage.id: stage for stage in snapshot.document.metadata.stages}
    if not stages:
        return None
    registered = ", ".join(sorted(stages))
    for objective in objectives:
        if objective.workflow_stage is not None and objective.workflow_stage not in stages:
            return (
                f"objective '{objective.title}' names an unregistered workflow_stage"
                f" '{objective.workflow_stage}'; registered stages: {registered}"
            )
    for objective in _leaves(objectives):
        stage = stages.get(objective.workflow_stage or "")
        if stage is None:
            return (
                f"objective '{objective.title}' requires a registered workflow_stage;"
                f" registered stages: {registered}"
            )
        if objective.owner and not stage.allows(objective.owner):
            return f"workflow stage {stage.id} requires specialist {stage.specialist}"
    return None


def _artifact_path(ref: str) -> str:
    path = PurePosixPath(ref)
    return str(path if path.is_absolute() else PurePosixPath("/workspace") / path)


def _stage_artifacts_error(
    stage: WorkflowStage, objectives: Sequence[Objective], check_artifacts: ArtifactCheck
) -> str | None:
    required = [_artifact_path(ref) for ref in stage.required_artifacts]
    recorded = {_artifact_path(ref) for objective in objectives for ref in objective.evidence_refs}
    missing = set(required) - recorded
    if missing:
        return f"workflow stage {stage.id} lacks recorded artifacts: {', '.join(sorted(missing))}"
    return check_artifacts(required) if required else None


def _reachable_leaves(
    target: Objective, objectives: Sequence[Objective], facts: Sequence[PlanFact]
) -> tuple[Objective, ...]:
    by_id = {row.id: row for row in objectives}
    fact_by_id = {fact.id: fact for fact in facts}
    pending = [target.id]
    visited: set[str] = set()
    while pending:
        identifier = pending.pop()
        if identifier in visited or identifier not in by_id:
            continue
        visited.add(identifier)
        row = by_id[identifier]
        pending.extend(row.blocked_by)
        pending.extend(
            identifier
            for group in row.any_of
            for identifier in group
            if identifier in by_id and by_id[identifier].status == ObjectiveStatus.COMPLETED
        )
        pending.extend(
            fact_by_id[fact_id].producer_id
            for fact_id in row.required_fact_ids
            if fact_id in fact_by_id
            and fact_by_id[fact_id].verified
            and fact_by_id[fact_id].evidence_refs
        )
        if row.id != target.id:
            pending.extend(child.id for child in objectives if child.parent_id == row.id)
    return tuple(row for row in _leaves(objectives) if row.id in visited and row.id != target.id)


def _declared_component_stages(
    objective: Objective, objectives: Sequence[Objective], facts: Sequence[PlanFact]
) -> set[str]:
    """Stages reachable from ``objective`` through declared DAG edges only.

    Walks blocked-by references, every any-of alternative and fact producers,
    regardless of objective status — this validates declared structure, not
    current progress.
    """
    by_id = {row.id: row for row in objectives}
    fact_by_id = {fact.id: fact for fact in facts}
    pending = [objective.id]
    visited: set[str] = set()
    stages: set[str] = set()
    while pending:
        identifier = pending.pop()
        if identifier in visited or identifier not in by_id:
            continue
        visited.add(identifier)
        row = by_id[identifier]
        stages.add(row.workflow_stage or "")
        pending.extend(row.blocked_by)
        pending.extend(ref for group in row.any_of for ref in group)
        pending.extend(
            fact_by_id[fact_id].producer_id
            for fact_id in row.required_fact_ids
            if fact_id in fact_by_id
        )
        pending.extend(child.id for child in objectives if child.parent_id == row.id)
    return stages


def _stage_depends_on_closure(stages: Mapping[str, WorkflowStage], stage_id: str) -> set[str]:
    pending = list(stages[stage_id].depends_on)
    closure: set[str] = set()
    while pending:
        predecessor_id = pending.pop()
        if predecessor_id in closure:
            continue
        closure.add(predecessor_id)
        pending.extend(stages[predecessor_id].depends_on)
    return closure


def _declared_edges_error(
    snapshot: WorkflowSnapshot,
    objectives: Sequence[Objective],
    facts: Sequence[PlanFact],
) -> str | None:
    """Require executable leaves to declare DAG edges into prerequisite stages.

    Without a declared edge the proof gate's reachable-leaf rule can never be
    satisfied, so a plan that omits them commits successfully and then blocks
    every dispatch with "workflow prerequisite stage incomplete". Reject such
    plans at commit time with an actionable message instead.

    Every failing leaf is reported at once, and objectives are identified by
    title: the IDs issued by a rejected submission are discarded with it, so
    naming them invites the agent to reference IDs that do not exist and to
    retry forever.
    """
    stages = {stage.id: stage for stage in snapshot.document.metadata.stages}
    if not stages:
        return None
    problems: list[str] = []
    for objective in _leaves(objectives):
        stage = stages.get(objective.workflow_stage or "")
        if stage is None:
            continue  # Binding errors are reported by validate_workflow_bindings.
        needed = _stage_depends_on_closure(stages, stage.id)
        if not needed:
            continue
        declared = _declared_component_stages(objective, objectives, facts)
        missing = sorted(needed - declared)
        if not missing:
            continue
        details: list[str] = []
        for stage_id in missing:
            holders = sorted(row.title for row in objectives if row.workflow_stage == stage_id)
            if holders:
                quoted = ", ".join(f"'{title}'" for title in holders)
                details.append(
                    f"stage '{stage_id}' already has objective(s) {quoted}"
                    " — declare blocked_by, any_of or required_fact_ids referencing them"
                )
            else:
                details.append(
                    f"this plan declares no objective in stage '{stage_id}' — add one with"
                    f" workflow_stage: {stage_id} and declare an edge into it"
                )
        problems.append(
            f"objective '{objective.title}' (stage {stage.id}) declares no dependency edge"
            f" into workflow stage(s) {', '.join(missing)}: " + "; ".join(details)
        )
    if not problems:
        return None
    return "\n".join(problems)


def validate_workflow_transition(
    snapshot: WorkflowSnapshot,
    objectives: Sequence[Objective],
    target: Objective,
    *,
    specialist: str,
    completing: bool,
    check_artifacts: ArtifactCheck,
    facts: Sequence[PlanFact] = (),
) -> str | None:
    """Require completed proof on this objective's OPPLAN dependency paths."""
    if not snapshot.document.metadata.stages:
        return None
    binding_error = validate_workflow_bindings(snapshot, objectives)
    if binding_error:
        return binding_error
    leaves = _leaves(objectives)
    if target.id not in {objective.id for objective in leaves}:
        return None  # Parent completion is governed by OPPLAN's child gate.
    stages = {stage.id: stage for stage in snapshot.document.metadata.stages}
    stage = stages[target.workflow_stage or ""]
    if specialist and not stage.allows(specialist):
        return f"workflow stage {stage.id} requires specialist {stage.specialist}"
    reachable = _reachable_leaves(target, objectives, facts)
    pending = list(stage.depends_on)
    visited: set[str] = set()
    while pending:
        predecessor_id = pending.pop()
        if predecessor_id in visited:
            continue
        visited.add(predecessor_id)
        predecessor = stages[predecessor_id]
        bound = tuple(
            row
            for row in reachable
            if row.workflow_stage == predecessor_id and row.status == ObjectiveStatus.COMPLETED
        )
        if not bound:
            return f"workflow prerequisite stage incomplete on dependency path: {predecessor_id}"
        errors = [_stage_artifacts_error(predecessor, (row,), check_artifacts) for row in bound]
        if all(errors):
            return errors[0]
        pending.extend(predecessor.depends_on)
    if completing:
        return _stage_artifacts_error(stage, (target,), check_artifacts)
    return None


def validate_workflow_plan(
    snapshot: WorkflowSnapshot,
    objectives: Sequence[Objective],
    check_artifacts: ArtifactCheck,
    facts: Sequence[PlanFact] = (),
) -> str | None:
    """Prevent replanning from invalidating proof for already active work."""
    error = validate_workflow_bindings(snapshot, objectives)
    if error:
        return error
    error = _declared_edges_error(snapshot, objectives, facts)
    if error:
        return error
    for objective in objectives:
        if objective.status in PREREQUISITE_BOUND_OBJECTIVE_STATUSES:
            error = validate_workflow_transition(
                snapshot,
                objectives,
                objective,
                specialist=objective.owner,
                completing=objective.status == ObjectiveStatus.COMPLETED,
                check_artifacts=check_artifacts,
                facts=facts,
            )
            if error:
                return error
    return None
