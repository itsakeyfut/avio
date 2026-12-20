#!/usr/bin/env bash
# Fails unless the workspace could be released today.
#
# 1. Every member meant to stay unpublished still has `publish = false`.
# 2. Every publishable member declares description, license (or
#    license-file), repository, readme, keywords and categories. `cargo
#    publish` itself only insists on the first two.
# 3. `cargo publish --dry-run --no-verify --workspace` packages every library
#    crate. `--workspace` resolves the internal ff-* dependencies against the
#    local members, so it passes before those versions are on crates.io, and
#    `--no-verify` skips the compile the test jobs already cover, so it needs
#    no FFmpeg.
#
# Usage: publish-readiness.sh
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

python="${PYTHON:-python3}"
errors="$(cargo metadata --format-version 1 --no-deps | "$python" -c '
import json, sys
unpublished = {"avio-examples"}
required = ["description", "license", "repository", "readme", "keywords", "categories"]
packages = json.load(sys.stdin)["packages"]
publishable = lambda p: p.get("publish") is None
for name in sorted(unpublished):
    p = next((p for p in packages if p["name"] == name), None)
    if p is None:
        print(f"{name}: expected an unpublished workspace member, but it was not found")
    elif publishable(p):
        print(f"{name}: expected `publish = false`, but it is publishable")
libraries = sorted(p["name"] for p in packages if publishable(p) and p["name"] not in unpublished)
for p in sorted(packages, key=lambda p: p["name"]):
    if p["name"] not in libraries:
        continue
    missing = []
    for field in required:
        if field == "license":
            if not (p.get("license") or p.get("license_file")):
                missing.append("license/license-file")
        elif not p.get(field):
            missing.append(field)
    if missing:
        print("%s: incomplete publish metadata, missing %s" % (p["name"], ", ".join(missing)))
')"

echo "cargo publish --dry-run --no-verify --workspace"
if ! cargo publish --dry-run --no-verify --workspace; then
    errors="${errors:+$errors
}\`cargo publish --dry-run --no-verify --workspace\` failed"
fi

if [ -n "$errors" ]; then
    echo
    echo "Publishing-readiness gate FAILED:" >&2
    printf '%s\n' "$errors" | sed 's/^/  - /' >&2
    exit 1
fi
echo
echo "Publishing-readiness gate passed."
