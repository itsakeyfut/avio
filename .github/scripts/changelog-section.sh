#!/usr/bin/env bash
# Prints the body of CHANGELOG.md's section for a version, for the GitHub
# Release notes: the lines after `## [<version>]` up to the next `## [`
# heading, without the trailing `---` separator or blank lines at either end.
# Fails when there is no such section or it is empty, so a release is never
# cut without notes.
#
# Usage: changelog-section.sh <version> [CHANGELOG.md]
set -euo pipefail

version="${1:?usage: changelog-section.sh <version> [CHANGELOG.md]}"
file="${2:-CHANGELOG.md}"

body="$(awk -v v="$version" '
    index($0, "## [" v "]") == 1 { inside = 1; next }
    inside && index($0, "## [") == 1 { exit }
    inside { print }
' "$file")"

# Drop trailing blank and `---` lines, then leading blank lines.
body="$(printf '%s\n' "$body" | awk '
    { line[NR] = $0 }
    END {
        last = NR
        while (last > 0 && (line[last] ~ /^[[:space:]]*$/ || line[last] ~ /^[[:space:]]*---[[:space:]]*$/)) last--
        first = 1
        while (first <= last && line[first] ~ /^[[:space:]]*$/) first++
        for (i = first; i <= last; i++) print line[i]
    }')"

if [ -z "${body//[[:space:]]/}" ]; then
    echo "error: $file has no \`## [$version]\` section, or it is empty" >&2
    exit 1
fi
printf '%s\n' "$body"
