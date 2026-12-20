#!/usr/bin/env bash
# Whether the release <tag> is unfinished: prints `true` when the tag exists
# at <sha> and its GitHub release is not published (none yet, or a draft),
# `false` when the tag is missing, points elsewhere, or its release is
# published. A re-run of the release job after a partial failure then
# finishes the release (release-version.sh, publish-release.sh) rather than
# skipping it. A lookup that fails stops the run: neither answer is guessed.
#
# Needs bash 4.4 or later, git (run in a checkout with the tags), and `gh`
# (authenticated through GH_TOKEN) on PATH.
#
# Usage: release-unfinished.sh <tag> <sha> <owner/repo>
set -euo pipefail
shopt -s inherit_errexit
# shellcheck source=lookup.sh
source "$(dirname "${BASH_SOURCE[0]}")/lookup.sh"

tag="${1:?the tag, v<version>}"
sha="${2:?the commit being released}"
repo="${3:?owner/repo}"
answer="$(mktemp)"
trap 'rm -f "$answer"' EXIT

# The commit the tag names, whether it is lightweight or annotated. Outside a
# repository git fails, and that stops the run rather than reading as "no
# tag"; inside one, a missing tag is the only failure left.
git rev-parse --git-dir > /dev/null
at="$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}" || true)"
if [ "$at" != "$sha" ]; then
    echo false
    exit 0
fi

# `gh release view` finds a draft too, and fails with exactly
# "release not found" when there is neither.
if lookup "$answer" "release not found" "release $tag" release view "$tag" -R "$repo" --json isDraft -q .isDraft; then
    if [ "$(cat "$answer")" = true ]; then echo true; else echo false; fi
else
    echo true
fi
