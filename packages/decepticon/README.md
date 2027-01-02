# decepticon

Opinionated Python agent framework built on `decepticon-core`. It contains
agent factories, middleware, tools, model routing, sandbox adapters, and the
runtime skill catalog. This package is available to library consumers; the
published v3.0.0 OSS installation runs the Rust Quantum Agent server instead.

This package lives in the workspace under `packages/decepticon/`. See the
umbrella [`README.md`](../../README.md) for the project overview,
[`docs/`](../../docs/) for architecture, and the current
[extension contract](../../docs/design/extension-contract.md) for the
core/framework/SDK boundaries.

## Install

```bash
pip install decepticon
```

Plugin authors should depend on `decepticon-sdk` instead.
