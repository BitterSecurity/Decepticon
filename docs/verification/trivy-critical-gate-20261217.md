# Trivy CRITICAL gate, 2026-12-17

Base: `origin/main` `b3b72e60`. This is the filesystem and IaC gate slice of
#1351. The existing `ci-ok` job requires `security`, so blocking scans belong in
that job. The separate SARIF workflow remains informational. Image scans remain
informational until each built image has a reviewed baseline.

The dated exception is scoped to the filesystem gate at
`.github/trivy/fs/.trivyignore`. A repository-root `.trivyignore` would also
apply to image scans, which could hide a real vulnerable installed package.
The exception covers only CVE-2026-61732 on the three editable first-party
packages recorded as `0.0.0` in `uv.lock`. The advisory lists fixed version
1.1.17, while the current middleware contains the merged #715 token
neutralization fix. Remove and recheck the exception when lockfile versions or
scanner matching change.

Local scanner: Trivy 0.77.0 release archive SHA256 verified against its release
checksum. With `TRIVY_CACHE_DIR=/home/catow/.cache/decepticon-trivy-0.77.0/cache`:

| Check | Exit | CRITICAL findings |
| --- | ---: | ---: |
| `trivy fs --scanners vuln --severity CRITICAL --ignore-unfixed --exit-code 1 --ignorefile /dev/null .` | 1 | 3, all CVE-2026-61732 |
| Same filesystem scan with `--ignorefile .github/trivy/fs/.trivyignore` | 0 | 0 |
| `trivy config --severity CRITICAL --exit-code 1 .` | 0 | 0 |

The scans used JSON output files and the same effective options; counts came
from their `Results` arrays. PyYAML parsed the changed workflow and confirmed
both Trivy steps are in `security`, which is in `ci-ok.needs`.

The pinned `trivy-action` can select a different Trivy version than local
0.77.0. Its exact-head hosted result remains an independent gate. Local
`actionlint` is unavailable. No Dockerfile or image input changed in this slice.
