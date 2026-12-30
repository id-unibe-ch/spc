#!/usr/bin/env bash
set -euo pipefail

tag="${1:-}"
manifest="${2:-Cargo.toml}"
number='(0|[1-9][0-9]*)'
prerelease="($number|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
semver="^v$number\\.$number\\.$number(-$prerelease(\\.$prerelease)*)?(\\+[0-9A-Za-z-]+(\\.[0-9A-Za-z-]+)*)?$"
if ! [[ "$tag" =~ $semver ]]; then
  echo "::error::Invalid release tag '$tag' (expected vX.Y.Z[-pre][+build])" >&2
  exit 1
fi

if ! version="$(awk '
  /^[[:space:]]*\[[^]]+\]/ {
    in_package = ($0 ~ /^[[:space:]]*\[workspace\.package\][[:space:]]*(#.*)?$/)
    next
  }
  in_package && /^[[:space:]]*version[[:space:]]*=/ {
    count++
    if ($0 !~ /^[[:space:]]*version[[:space:]]*=[[:space:]]*"[^"]+"[[:space:]]*(#.*)?$/) {
      invalid = 1
      next
    }
    value = $0
    sub(/^[^"]*"/, "", value)
    sub(/".*$/, "", value)
  }
  END {
    if (count != 1 || invalid) exit 1
    print value
  }
' "$manifest")"; then
  echo "::error::Expected exactly one valid [workspace.package] version in $manifest" >&2
  exit 1
fi

if [[ "$version" != "${tag#v}" ]]; then
  echo "::error::Release tag '$tag' does not match [workspace.package] version '$version'" >&2
  exit 1
fi
echo "Release tag $tag matches Cargo.toml version $version"
