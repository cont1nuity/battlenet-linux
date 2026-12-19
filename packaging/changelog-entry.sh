#!/bin/sh
# Adds "## <version>" with the lines of <notes file> to CHANGELOG.md, above the newest entry; does nothing when the version
# already has one.
#   packaging/changelog-entry.sh 0.1.2 notes.md
set -eu
version=$1
notes=$2
changelog=${CHANGELOG:-CHANGELOG.md}
if grep -q "^## $version\$" "$changelog"; then
    exit 0
fi
awk -v v="$version" -v f="$notes" '
    /^## / && !done {
        print "## " v "\n"
        while ((getline line < f) > 0) print line
        print ""
        done = 1
    }
    { print }
' "$changelog" > "$changelog.new"
mv "$changelog.new" "$changelog"
