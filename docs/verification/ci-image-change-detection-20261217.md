# CI image change detection, 2026-12-17

This task started from `origin/main` `549cc883`. The earlier #1351 branch
contains other release and supply-chain changes. This slice changes only the
current CI image filters and Compose configuration checks.

The Docker build matrix reads the `docker` filter's `changes` output as image
names. Before this change, five Dockerfiles had no matching filter key:
`skillogy`, `c2-havoc`, `quantum-agent`, `rea`, and `public-web`. A change to
their Dockerfile or copied source could therefore skip the image build. The
regression test failed against the old workflow and now checks every
`containers/*.Dockerfile` against its matrix key. For the five new lanes, it
reads literal local `COPY` and `ADD` inputs from each Dockerfile and checks
their existing files against the filter. A synthetic unmatched `COPY` confirms
that a future input can fail the test. Stage copies are excluded; unsupported
variable, wildcard, or JSON-form sources fail visibly instead of being skipped.
The test also checks existing Python scripts and config paths and both Compose
overlays.

## Local verification

- `python3 tests/ci/test_ci_image_paths.py`: 5 tests passed.
- `python3 tests/ci/test_ci_aggregate.py`: 5 tests passed.
- The existing base, base plus dev, and base plus dev plus watch Compose
  configurations passed `docker compose config --quiet`.
- `docker compose -f docker-compose.yml -f docker-compose.havoc.yml config --quiet`: passed with an empty, gitignored `.env`.
- `DECEPTICON_QUANTUM_UID=1000 DECEPTICON_QUANTUM_GID=1000 DECEPTICON_QUANTUM_MODEL=ci-validation docker compose -f docker-compose.yml -f docker-compose.quantum.yml config --quiet`: passed with the same `.env`.
- `yaml.safe_load` parsed `.github/workflows/ci.yml`. Ruff check and format
  passed for the new test file; `git diff --check` passed.

No Docker image was built in this slice. The local `actionlint` executable is
not installed. GitHub checks at the PR's exact head must be recorded before
merge. Havoc remains absent from release promotion and recovery because the
release workflow does not produce a Havoc image.
