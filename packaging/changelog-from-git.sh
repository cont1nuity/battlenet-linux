#!/bin/sh
# Prints "- <subject>" for the commits in <range> that change the client: the ones that touch crates/ and whose subject
# is not about the build, CI, docs, screenshots or lint fixes. Used for release notes when nobody wrote any.
#   packaging/changelog-from-git.sh v0.1.9..v0.2.0
set -eu
range=$1
skip='^(ci|docs|chore|build|test)(\(.*\))?:|clippy|lint|screenshot|workflow|\bCI\b|container|AppImage|release (build|error|notes)|cargo\.lock|dependenc|readme|changelog|\bdocs?\b|typo'
git log --no-merges --reverse --pretty='%H %s' "$range" | while read -r hash subject; do
    git diff-tree --no-commit-id --name-only -r "$hash" | grep -q '^crates/' || continue
    printf '%s\n' "$subject" | grep -Eiq "$skip" && continue
    printf -- '- %s\n' "$subject"
done
