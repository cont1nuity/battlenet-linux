#!/usr/bin/env bash
# Checks that the launcher still looks like the official Battle.net app: the versions of the app and its downloader (the
# Agent) in the user agents are the ones Blizzard currently ships, and (when the logs of an official install are at hand)
# the Chrome it reports is ours too.
#
#   packaging/check-official-client.sh                 # version only, needs nothing but curl
#   OFFICIAL_LOGS=~/Faugus/battlenet/drive_c/users/steamuser/AppData/Local/Battle.net/Logs packaging/check-official-client.sh
#
# Exits 1 when something differs and says what to change; a failed lookup exits 2 so that an outage is not taken for a change.
set -euo pipefail
cd "$(dirname "$0")/.."

src=crates/webproto/src/lib.rs
ours=$(sed -n 's/^pub const OFFICIAL_CLIENT_VERSION: &str = "\(.*\)";/\1/p' "$src")
ours_chrome=$(sed -n 's/^pub const OFFICIAL_CHROME_VERSION: &str = "\(.*\)";/\1/p' "$src")
ours_agent=$(sed -n 's/^pub const OFFICIAL_AGENT_VERSION: &str = "\(.*\)";/\1/p' "$src")
[ -n "$ours" ] && [ -n "$ours_chrome" ] && [ -n "$ours_agent" ] || { echo "no OFFICIAL_CLIENT_VERSION / OFFICIAL_CHROME_VERSION / OFFICIAL_AGENT_VERSION in $src" >&2; exit 2; }

# Blizzard's version service lists each product per region; the US line is what the installer downloads.
version_of() {
    local table v
    table=$(curl -fsS --max-time 30 --retry 3 "https://us.version.battle.net/v2/products/$1/versions") || { echo "could not read the version service" >&2; return 1; }
    v=$(printf '%s\n' "$table" | awk -F'|' '$1 == "us" { print $6; exit }')
    [[ "$v" =~ ^[0-9]+(\.[0-9]+){3}$ ]] || { echo "unexpected answer from the version service: $v" >&2; return 1; }
    echo "$v"
}
current=$(version_of bna) || exit 2
agent=$(version_of agent) || exit 2

status=0
if [ "$current" != "$ours" ]; then
    echo "The official Battle.net app is $current, the launcher says $ours."
    echo "Update OFFICIAL_CLIENT_VERSION and the version inside USER_AGENT and APP_USER_AGENT in $src, then check the Chrome version below."
    status=1
else
    echo "Battle.net app version: $current (same as ours)"
fi
if [ "$agent" != "$ours_agent" ]; then
    echo "The official downloader is $agent, the launcher says $ours_agent."
    echo "Update OFFICIAL_AGENT_VERSION and AGENT_USER_AGENT in $src."
    status=1
else
    echo "Downloader version: $agent (same as ours)"
fi

# The app's own logs name the user agent of its browser, Chrome version included; that is not published anywhere else.
if [ -n "${OFFICIAL_LOGS:-}" ]; then
    seen=$(grep -rhoE 'Battle\.net/[0-9.]+ \(retail\) Chrome/[0-9.]+' "$OFFICIAL_LOGS" 2>/dev/null | sort -u | tail -n1 || true)
    if [ -z "$seen" ]; then
        echo "no user agent found in $OFFICIAL_LOGS" >&2
        [ "$status" -eq 0 ] && status=2
    else
        want="Battle.net/$ours (retail) Chrome/$ours_chrome"
        if [ "$seen" != "$want" ]; then
            echo "The official app's logs say '$seen', the launcher sends '$want'."
            echo "Update OFFICIAL_CHROME_VERSION, OFFICIAL_CLIENT_VERSION and USER_AGENT in $src."
            status=1
        else
            echo "Browser user agent in the app's logs: same as ours"
        fi
    fi
fi
[ -n "${GITHUB_OUTPUT:-}" ] && echo "current=$current (downloader $agent)" >> "$GITHUB_OUTPUT"
exit $status
