# The one way the release scripts ask GitHub something, sourced by them.
#
# lookup <answer> <absent> <what> <gh arguments...>
#
# Runs `gh <gh arguments>`, its standard output into the file <answer> and
# its standard error kept apart, so that a warning on a lookup that worked
# is never taken for the answer. Returns 0 when gh answered, and 1 when it
# failed saying <absent>, the text gh gives when the thing looked up is not
# there ("release not found"); an empty <absent> means it is always there.
# Any other failure (the network, the API, authentication) says so with
# <what> and gh's own words, and ends the run: a failed lookup is never read
# as an answer, nor as "not there".
#
# Called inside $(...), the exit ends only that subshell; the release
# scripts run with `set -e` and `inherit_errexit`, so the run ends there too.
lookup() {
    local answer="$1" absent="$2" what="$3" err
    shift 3
    err="$(mktemp)"
    if gh "$@" > "$answer" 2> "$err"; then
        rm -f "$err"
        return 0
    fi
    if [ -n "$absent" ] && grep -qF "$absent" "$err"; then
        rm -f "$err"
        return 1
    fi
    echo "could not look up $what: $(cat "$err")" >&2
    rm -f "$err"
    exit 1
}
