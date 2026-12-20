#!/usr/bin/env bash
# Whether the workspace version may be released from this release branch,
# and as what (docs/specs/release.md). Reads the
# repository's tags on stdin, one per line, and prints one word:
#
#   candidate  a release candidate, x.y.z-rc.n: a GitHub pre-release
#   latest     a final release above every final released: made the latest
#   final      any other final release (an older line's patch): not latest
#
# It fails, naming the rule, when the version is not x.y.z or x.y.z-rc.n (no
# leading zero, at most nine digits, n of 1 or more), the branch is not release-<its x.y.z>, the release line already has a final at or above it, a
# candidate is not the next number after the last one, or a final has no
# candidate before it. Tags of any other form are not releases and are
# ignored. When <unfinished> is `true`, this version's own tag is this run's
# unfinished release (release-unfinished.sh) and is not counted.
#
# Usage: git tag -l | release-version.sh <branch> <version> [<unfinished>]
set -euo pipefail

branch="${1:?the release branch}"
version="${2:?the workspace version}"
unfinished="${3:-false}"
# At most nine digits a part, so no number overflows bash's arithmetic.
n='(0|[1-9][0-9]{0,8})'
plain="^$n\\.$n\\.$n\$"
candidate="^($n\\.$n\\.$n)-rc\\.([1-9][0-9]{0,8})\$"

fail() { echo "$*" >&2; exit 1; }
# -1, 0 or 1 as x.y.z $1 is below, equal to or above x.y.z $2, by number.
compare() {
    local a1 a2 a3 b1 b2 b3
    IFS=. read -r a1 a2 a3 <<< "$1"
    IFS=. read -r b1 b2 b3 <<< "$2"
    if (( a1 != b1 )); then (( a1 > b1 )) && echo 1 || echo -1
    elif (( a2 != b2 )); then (( a2 > b2 )) && echo 1 || echo -1
    elif (( a3 != b3 )); then (( a3 > b3 )) && echo 1 || echo -1
    else echo 0
    fi
}

if [[ "$version" =~ $plain ]]; then
    release="$version"
    number=""
elif [[ "$version" =~ $candidate ]]; then
    release="${BASH_REMATCH[1]}"
    number="${BASH_REMATCH[5]}"
else
    fail "version $version is neither x.y.z nor x.y.z-rc.n, the only forms avio releases"
fi
# One rule for the branch's name and the version both: the branch is
# release-<x.y.z> for the version's own x.y.z, which is already checked.
[ "$branch" = "release-$release" ] ||
    fail "version $version is released from release-$release, not $branch"
[ "$release" != 0.0.0 ] || fail "0.0.0 means not released yet, and is never released"

# A tag of a release's form with a part too long to compare stops the run:
# ignored, it could hide a release already made.
long='[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?'
finals=()
last_candidate=0
while IFS= read -r tag; do
    [ "$tag" = "v$version" ] && [ "$unfinished" = true ] && continue
    name="${tag#v}"
    [ "$name" != "$tag" ] || continue
    if [[ "$name" =~ ^$long$ ]] && ! [[ "$name" =~ $plain || "$name" =~ $candidate ]] &&
        [[ "$name" =~ [0-9]{10} ]]; then
        fail "tag $tag has a part of more than nine digits, which avio never releases; remove it"
    fi
    if [[ "$name" =~ $plain ]]; then
        finals+=("$name")
    elif [[ "$name" =~ $candidate ]] && [ "${BASH_REMATCH[1]}" = "$release" ]; then
        (( BASH_REMATCH[5] > last_candidate )) && last_candidate="${BASH_REMATCH[5]}"
    fi
done

line="${release%.*}"
for final in "${finals[@]}"; do
    if [ "${final%.*}" = "$line" ] && [ "$(compare "$final" "$release")" -ge 0 ]; then
        fail "the release line $line already has the final release $final, at or above $version"
    fi
done

if [ -n "$number" ]; then
    (( number == last_candidate + 1 )) ||
        fail "release candidate $version is not the next after $( (( last_candidate )) && echo "rc.$last_candidate" || echo "none"); it is rc.$((last_candidate + 1))"
    echo candidate
    exit 0
fi

(( last_candidate > 0 )) || fail "the final release $version has no release candidate before it"
for final in "${finals[@]}"; do
    # Never equal: a final at or above it in its own line was refused.
    if [ "$(compare "$release" "$final")" -lt 0 ]; then
        echo final
        exit 0
    fi
done
echo latest
