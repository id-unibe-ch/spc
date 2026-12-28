#!/usr/bin/env bash
# Writes a semantic version into the [workspace.package] section of Cargo.toml and Cargo.lock.
# Usage: set-version.sh <version>
set -euo pipefail

version="${1:-}"
if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]]; then
  echo "::error::'$version' is not a semantic version (expected X.Y.Z[-pre][+build])" >&2
  exit 1
fi

# Only the [workspace.package] version line, which is the first top-level `version =`.
awk -v v="$version" '!done && /^version = "/ { sub(/"[^"]*"/, "\"" v "\""); done=1 } { print }' \
  Cargo.toml > Cargo.toml.tmp && mv Cargo.toml.tmp Cargo.toml
cargo update --workspace
grep -m1 '^version = ' Cargo.toml
