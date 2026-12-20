#!/usr/bin/env bash
# Every action a workflow or a local action uses is pinned to a full
# commit SHA: a tag can be moved to other code after it was reviewed, a
# commit cannot. A Docker image must be pinned by its sha256 digest, and a
# local action (./...) must be one under .github/actions, or a workflow
# file under .github/workflows called as a reusable workflow; both are read
# at the caller's own commit, so nothing can move under them.
#
#   bash check-pinned-actions.sh [dir...]
#
# Prints each reference that is not pinned, as file:line, and exits 1 if
# there is one, if a dir is missing, or if no workflow was found to check.
# With no dir, checks .github/workflows and .github/actions under the
# repository root.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
if [ "$#" -eq 0 ]; then
    set -- "$root/.github/workflows" "$root/.github/actions"
fi

bad=0
for dir in "$@"; do
    if [ ! -d "$dir" ]; then
        echo "$dir: not a directory" >&2
        bad=1
    fi
done
[ "$bad" -eq 0 ] || exit 1

# `uses` as a key anywhere on a line: `- uses:`, `uses:` after another key,
# in a flow mapping (`{ uses: ... }`), or quoted (`"uses":`), with the value
# up to a `,`, `}`, space or comment.
key='(^|[{,[:space:]-])["'"'"']?uses["'"'"']?[[:space:]]*:'
checked=0
while IFS= read -r file; do
    checked=$((checked + 1))
    # One file at a time, so a path's own `:` (a Windows drive) never
    # meets grep's `line:text`.
    while IFS= read -r hit; do
        line="${hit%%:*}"
        # The comment dropped first, then the value after the first `uses`
        # on the line: a pinned value written in a comment, or a later
        # key, must not stand in for the one that is used.
        text="$(printf '%s' "${hit#*:}" | sed -E 's/[[:space:]]#.*$//')"
        # `uses` more than once (a second key, or the word inside another
        # value such as `reuses`) cannot be read surely: refused, not
        # guessed at.
        if [ "$(printf '%s' "$text" | grep -o 'uses' | wc -l)" -ne 1 ]; then
            echo "$file:$line: more than one \`uses\` on the line; put each on its own"
            bad=1
            continue
        fi
        value="${text#*uses}"
        value="$(printf '%s' "$value" | sed -E "s/^[\"']?[[:space:]]*:[[:space:]]*//")"
        action="$(printf '%s' "$value" | sed -E "s/^[\"']//; s/[\"']?[[:space:]]*([,}].*)?$//; s/[\"'].*$//")"
        ok=0
        case "$action" in
            '') ;;
            # Under .github/actions, with no `..` to climb out of it.
            *..*) ;;
            # A reusable workflow: a .yml or .yaml file directly in
            # .github/workflows, the only place GitHub calls one from, and so
            # one of the files this run checks itself.
            ./.github/workflows/*.yml | ./.github/workflows/*.yaml)
                case "${action#./.github/workflows/}" in
                    */*) ;;
                    *) [ -f "$root/${action#./}" ] && ok=1 ;;
                esac
                ;;
            ./*) [ -d "$root/${action#./}" ] && case "${action#./}" in .github/actions/*) ok=1 ;; esac ;;
            docker://*) printf '%s' "$action" | grep -Eq '@sha256:[0-9a-f]{64}$' && ok=1 ;;
            *) printf '%s' "$action" | grep -Eq '@[0-9a-f]{40}$' && ok=1 ;;
        esac
        if [ "$ok" -eq 0 ]; then
            echo "$file:$line: ${action:-(no value on the line)} is not pinned to a commit SHA"
            bad=1
        fi
    done < <(grep -nE "$key" "$file")
done < <(find "$@" -type f \( -name '*.yml' -o -name '*.yaml' \) | sort)

if [ "$checked" -eq 0 ]; then
    echo "no workflow or action file found in $*" >&2
    exit 1
fi
exit "$bad"
