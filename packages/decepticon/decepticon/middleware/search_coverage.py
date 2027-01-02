"""Coverage recorded on ``info_entry`` artifacts, and its check at search closure."""

from collections.abc import Set
from typing import Final

from decepticon.artifacts import Artifact, ArtifactDraft, ArtifactKind, ArtifactRegistry
from decepticon.middleware.search_policy import SearchContractError

OPEN_OUTCOME: Final = "needs_follow_up"
_EXPLAINED_OUTCOMES: Final = ("ruled_out", "not_applicable", OPEN_OUTCOME)
COVERAGE_OUTCOMES: Final = ("reported", "no_issue_found", *_EXPLAINED_OUTCOMES)
_MAX_LISTED: Final = 12


def check_coverage_metadata(draft: ArtifactDraft) -> None:
    """Reject a malformed ``metadata.coverage`` on a new or edited info entry.

    Runs on writes only, so registries saved before this check still load.
    """
    if draft.kind != ArtifactKind.INFO_ENTRY or "coverage" not in draft.metadata:
        return
    coverage = draft.metadata["coverage"]
    outcome = coverage.get("outcome") if isinstance(coverage, dict) else None
    if (
        not isinstance(coverage, dict)
        or outcome not in COVERAGE_OUTCOMES
        or any(
            not isinstance(value := coverage.get(key), str) or not value.strip()
            for key in ("surface", "risk_area")
        )
    ):
        raise SearchContractError(
            "metadata.coverage on an info_entry must be an object with non-empty surface and "
            f"risk_area strings and an outcome of {', '.join(COVERAGE_OUTCOMES)}"
        )
    if outcome in _EXPLAINED_OUTCOMES and not draft.body.strip():
        raise SearchContractError(
            f"Coverage outcome {outcome} needs its evidence or reason in the entry body"
        )


def _is_open(draft: ArtifactDraft) -> bool:
    coverage = draft.metadata.get("coverage")
    return isinstance(coverage, dict) and coverage.get("outcome") == OPEN_OUTCOME


def _missing_from_report(item: Artifact, reported: Set[str]) -> str | None:
    committed = item.revisions[-1].draft if item.revisions else None
    if item.draft.kind != ArtifactKind.INFO_ENTRY or not (
        _is_open(item.draft) or (committed is not None and _is_open(committed))
    ):
        return None
    if item.draft != committed:
        return "uncommitted"
    if str(item.document_uuid) not in reported:
        return "latest revision not linked"
    return None


def check_open_coverage(registry: ArtifactRegistry, reported: Set[str]) -> None:
    """Require the report to link every coverage entry that still needs follow-up.

    ``reported`` holds the UUIDs the report links at their latest revision.
    """
    missing = [
        f"{item.label} {item.document_uuid} ({problem})"
        for item in registry.artifacts.values()
        if (problem := _missing_from_report(item, reported))
    ]
    if not missing:
        return
    remaining = len(missing) - _MAX_LISTED
    more = f"; {remaining} more: inspect_artifacts to list them" if remaining > 0 else ""
    raise SearchContractError(
        f"The assessment report omits {len(missing)} coverage entry(ies) that need follow-up: "
        f"{', '.join(missing[:_MAX_LISTED])}{more}. Finish the test and update the entry, or "
        "link its latest committed revision from the report. Commit the changes, then retry "
        "finalize_search."
    )
