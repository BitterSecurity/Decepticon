# Python JSON backend security verification

Measured on 2026-12-12 KST from `fix/replace-vulnerable-orjson`, based on
Decepticon `main` `f5321cc2c64e706adbb51c4271e2e114a4109314`.

The new `pip-audit` finding on PR #1312 reported PYSEC-2026-4403,
PYSEC-2026-4405, and PYSEC-2026-4406 in locked `orjson 3.11.9`. Trail of Bits
reports no fixed upstream release as of this date and recommends either
migration to another JSON library or its temporary `meteorjson` fork. The
workspace uses `meteorjson[orjson]` while Python LangGraph packages still
import the old module name. uv's root `exclude-dependencies` removes the
upstream distribution from this workspace resolution.

## Local evidence

- uv 0.13.14 resolved 198 packages, removed `orjson 3.11.9`, and added
  `meteorjson 3.13.0` plus `meteorjson-orjson 0.1.0`. `uv lock --check` passed.
- A fresh isolated Python 3.13.7 virtual environment installed only the two
  replacement distributions. `import orjson` and `import meteorjson` resolved
  to the same module; JSON encode/decode passed; no `orjson` distribution was
  installed. `scripts/verify_json_backend.py` passed in that environment.
- The repository's `scripts/export_audit_requirements.py` output listed the
  two replacement distributions and no `orjson`. `pip-audit --disable-pip
  --no-deps --requirement` on that exact export reported no known
  vulnerabilities (exit 0).
- The `ghcr.io/astral-sh/uv:0.13.14` image manifest was available for amd64
  and arm64. `git diff --check` passed.

The installed local uv 0.8.15 printed an unknown-field warning for
`exclude-dependencies` but returned success, so the Docker image and CI/release
workflow versions were raised to 0.13.14. The Python Docker build and full
application test suite could not be run locally because Windows C: free fell
below the user's 5 GiB build admission. The exact PR head passed hosted Python
lint, type checking and tests, the LangGraph Docker build, amd64 and arm64
Docker checks, and the required security checks. The Windows launcher job
passed on a rerun after an initial environment-related failure. These hosted
results do not replace a local end-to-end service run, which remains a v3
integration gate.

This protects the uv workspace and its Python Docker image. Independently
installed Python wheels may still install upstream
`orjson` through LangGraph dependencies; wheel distribution needs separate
resolution or retirement with the Rust runtime. The temporary fork's
maintenance commitment ends 2027-05-31, so it is not the final v3 dependency
design.

Sources: [Trail of Bits advisory](https://blog.trailofbits.com/2026/12/10/unpatched-critical-vulnerabilities-in-orjson/),
[meteorjson PyPI guidance](https://pypi.org/project/meteorjson/), and
[uv exclusion settings](https://docs.astral.sh/uv/reference/settings/#exclude-dependencies).
