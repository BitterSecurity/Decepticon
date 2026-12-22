#!/usr/bin/env bash
set -euo pipefail

tag=${GITHUB_REF_NAME:?}
version=${tag#v}
# Stamp the entire workspace so uv resolves the three distributions in lockstep.
sed -i 's/^version = "[^"]*"/version = "'"$version"'"/' \
    pyproject.toml \
    packages/decepticon-core/pyproject.toml \
    packages/decepticon/pyproject.toml \
    packages/decepticon-sdk/pyproject.toml
sed -i 's/"decepticon-core"/"decepticon-core=='"$version"'"/' \
    packages/decepticon/pyproject.toml \
    packages/decepticon-sdk/pyproject.toml
sed -i 's/"decepticon"/"decepticon=='"$version"'"/' \
    packages/decepticon-sdk/pyproject.toml
