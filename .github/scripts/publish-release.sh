#!/usr/bin/env bash
# Tags <tag> at <sha> and publishes its GitHub release with the notes in
# <notes-file>, for the release job of .github/workflows/release.yml. The
# release carries no files: the crates are on crates.io. <kind> is
# release-version.sh's answer: a `candidate` is published as a pre-release,
# a `latest` final is made the latest release, and any other `final` is
# published saying it is not, since GitHub would otherwise make it the
# latest (docs/specs/release.md).
#
# The tag is made at this commit and checked through GitHub before the
# release is published; a draft is emptied of any file and given this run's
# notes; a published release is never changed and stops the run. Any lookup
# that fails stops the run: only "release not found" is read as no release.
# Run again after a partial failure, the script finishes what was left: an
# existing tag at this commit is kept, and a draft is filled again. The
# release job reaches it again on a re-run because the version checks
# release an unfinished version once more (release-unfinished.sh).
#
# Needs `gh` (authenticated through GITHUB_TOKEN) and `jq` on PATH.
#
# Usage: publish-release.sh <tag> <sha> <owner/repo> <notes-file> <kind>
set -euo pipefail
# A failed `gh` inside `$(...)` stops the run too: bash otherwise clears -e
# in command substitutions, and a lookup that failed would read as "no tag".
shopt -s inherit_errexit
# shellcheck source=lookup.sh
source "$(dirname "${BASH_SOURCE[0]}")/lookup.sh"

tag="${1:?the tag, v<version>}"
sha="${2:?the commit to tag}"
repo="repos/${3:?owner/repo}"
notes="${4:?the release notes file}"
kind="${5:?candidate, latest or final}"
case "$kind" in
    candidate) publish=(--draft=false --prerelease) ;;
    latest) publish=(--draft=false --latest) ;;
    final) publish=(--draft=false --latest=false) ;;
    *) echo "the kind of release is candidate, latest or final, not $kind" >&2; exit 1 ;;
esac
[ -f "$notes" ] || { echo "$notes: no release notes" >&2; exit 1; }
state="$(mktemp)"
refs="$(mktemp)"
trap 'rm -f "$state" "$refs"' EXIT

# The commit the tag points at, or nothing when there is no tag.
tagged() {
    local type at
    lookup "$refs" "" "tag $tag" api "$repo/git/matching-refs/tags/$tag"
    type="$(jq -r --arg r "refs/tags/$tag" '.[] | select(.ref == $r) | .object.type' "$refs")"
    at="$(jq -r --arg r "refs/tags/$tag" '.[] | select(.ref == $r) | .object.sha' "$refs")"
    if [ "$type" = tag ]; then
        lookup "$refs" "" "tag $tag" api "$repo/git/tags/$at" -q .object.sha
        at="$(cat "$refs")"
    fi
    echo "$at"
}

at="$(tagged)"
if [ -z "$at" ]; then
    gh api "$repo/git/refs" -f ref="refs/tags/$tag" -f sha="$sha" > /dev/null
    at="$(tagged)"
fi
if [ "$at" != "$sha" ]; then
    echo "$tag points at ${at:-nothing}, not $sha" >&2
    exit 1
fi

# Only "release not found" means there is none: any other failure of the
# lookup (the network, the API) stops the run rather than creating a second
# release for the tag.
if lookup "$state" "release not found" "release $tag" release view "$tag" --json isDraft,assets; then
    # Published already: never changed, and never taken for this run's work.
    # A run cannot get here after its own success (the version check then
    # refuses the version as released already), so a person looks.
    if [ "$(jq -r .isDraft "$state")" != true ]; then
        echo "$tag is already published; nothing is changed, look at it by hand" >&2
        exit 1
    fi
    # A draft: emptied, then given this run's notes.
    jq -r '.assets[].name' "$state" | while read -r name; do
        gh release delete-asset "$tag" "$name" --yes
    done
    gh release edit "$tag" --notes-file "$notes" --title "$tag"
else
    gh release create "$tag" --draft --verify-tag --title "$tag" --notes-file "$notes"
fi

lookup "$state" "" "release $tag" release view "$tag" --json assets -q '.assets[].name'
if [ -s "$state" ]; then
    echo "draft $tag holds [$(sort "$state" | paste -sd, -)], and a release carries no files" >&2
    exit 1
fi
gh release edit "$tag" "${publish[@]}"
# Public now: the tag must still be this commit.
at="$(tagged)"
if [ "$at" != "$sha" ]; then
    echo "$tag points at ${at:-nothing}, not $sha" >&2
    exit 1
fi
