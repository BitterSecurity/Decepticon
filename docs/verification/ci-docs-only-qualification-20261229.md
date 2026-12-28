# Docs-only CI qualification

This documentation-only change exercises the path filters in PR #2113 against
its own branch as the base. The expected required checks are `Detect changes`,
`Secret scan (TruffleHog)`, and `CI OK (required status)`. The dependency audit
and actionlint lanes should intentionally skip because this change touches no
workflow or dependency input.

This is a disposable synthetic qualification PR. Its check conclusions and
limitations will be recorded after the hosted run; it is not release evidence.
