#!/bin/sh
# The GitLab release description for a tag: that version's section of CHANGELOG.md, with the links that point at files
# in the repository made absolute (a release page is not inside the repository, so a relative link would be dead).
#
#     sh scripts/release-notes.sh v0.4.0
#
# Uses $CI_PROJECT_URL when it is set (CI), else the public project URL.
set -eu
tag="${1:?usage: release-notes.sh vX.Y.Z}"
ver="${tag#v}"
base="${CI_PROJECT_URL:-https://gitlab.com/mstransky/dibs-lock}/-/blob/$tag"

body=$(awk -v ver="$ver" '
  /^## / { if (on) exit; on = (index($0, "## " ver " ") == 1 || $0 == "## " ver) ; next }
  on' CHANGELOG.md)
[ -n "$body" ] || { echo "no section for $ver in CHANGELOG.md" >&2; exit 1; }

printf '%s\n' "$body" | sed -E "s#\]\((docs|sdk|examples|crates|scripts)/#]($base/\1/#g"
