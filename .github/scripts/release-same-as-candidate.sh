#!/usr/bin/env bash
# Whether the final release <x.y.z> at <sha> is its last release candidate
# with only the version and the changelog changed: fails, naming what else
# differs, so a fix or a dependency taken in after the last candidate never
# reaches a final release untried (docs/specs/release.md). CHANGELOG.md may
# differ freely. Cargo.toml, and Cargo.lock where the candidate tracked one,
# must be the candidate's with its version, `x.y.z-rc.n`, written as `x.y.z`
# wherever it appears quoted, and nothing else changed. Run in a checkout
# with the tags. Prints the last candidate's tag, for the caller to check
# that its release is published.
#
# Usage: release-same-as-candidate.sh <x.y.z> <sha>
set -euo pipefail
shopt -s inherit_errexit

release="${1:?the final version, x.y.z}"
sha="${2:?the commit being released}"
# A missing repository or commit stops here, in git's words, rather than
# reading as "no candidate" or "nothing differs" below.
git rev-parse --verify --quiet "$sha^{commit}" > /dev/null ||
    { echo "$sha is not a commit in this repository" >&2; exit 1; }

last="$(git tag -l "v$release-rc.*" | grep -E "^v$release-rc\\.[1-9][0-9]{0,8}\$" |
    sed "s/^v$release-rc\\.//" | sort -n | tail -1 || true)"
[ -n "$last" ] || { echo "the final release $release has no release candidate before it" >&2; exit 1; }
candidate="v$release-rc.$last"

others="$(git diff --name-only "$candidate" "$sha" |
    grep -v -x -e Cargo.toml -e Cargo.lock -e CHANGELOG.md || true)"
if [ -n "$others" ]; then
    echo "the final release $release differs from $candidate beyond Cargo.toml, Cargo.lock and CHANGELOG.md:" >&2
    echo "$others" >&2
    exit 1
fi

# The candidate's manifests, its version rewritten as the final's: equal to
# the final's, or something besides the version changed.
quoted="\"$(sed 's/\./\\./g' <<< "$release-rc.$last")\""
for file in Cargo.toml Cargo.lock; do
    # This repository does not track Cargo.lock; compared only where it is.
    git cat-file -e "$candidate:$file" 2> /dev/null || [ "$file" = Cargo.toml ] || continue
    if ! diff <(git show "$candidate:$file" | sed "s/$quoted/\"$release\"/g") \
        <(git show "$sha:$file") > /dev/null; then
        echo "the final release $release changes $file beyond its version since $candidate" >&2
        exit 1
    fi
done
echo "$candidate"
