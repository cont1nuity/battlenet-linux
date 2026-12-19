#!/bin/sh
# Starts a web helper with the GTK environment of the AppImage. Only the helpers get it, so games started from the
# launcher do not inherit the bundled GTK paths.
HERE="$(dirname "$(readlink -f "$0")")"
export APPDIR="${APPDIR:-$(readlink -f "$HERE/../..")}"
for hook in "$APPDIR"/apprun-hooks/*.sh; do
    [ -f "$hook" ] && . "$hook"
done
exec "$APPDIR/usr/libexec/bnr/@NAME@" "$@"
