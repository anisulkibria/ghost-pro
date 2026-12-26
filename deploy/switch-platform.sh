#!/bin/bash
# Put Vuuut Pro on another of its kept builds, and back if that one does not
# come up. Started by the agent as a unit of its own (pro_web::versions), as
# the agent is one of the programs restarted here. The sites are not touched.
#
# RUN       the deployment folder, with pro.json in it
# PRO_ENV   as for the services
# LINK      the link the services start the platform through
# NEW, ID   the folder of the build to go to, and its name
# DATABASE  the platform's database when it is a file, or empty
# REPORT    where to say how it went
# PANEL     the panel's socket
set -u
cd "$RUN" || exit 1

OLD=$(readlink -f "$LINK")
COPY=
report() {
    printf '{"state":"%s","id":"%s","message":"%s"}\n' "$1" "$ID" "$2" > "$REPORT.tmp"
    chown --reference="$(dirname "$REPORT")" "$REPORT.tmp"
    mv "$REPORT.tmp" "$REPORT"
}
point() {
    ln -sfn "$1" "$LINK.new"
    mv -T "$LINK.new" "$LINK"
}
# Whether these are up and the panel answers with a page. One that keeps
# falling over is not waited for.
well() {
    for _ in $(seq 60); do
        sleep 1
        for unit in "$@"; do
            [ "$(systemctl show --property=NRestarts --value "$unit")" -ge 3 ] && return 1
        done
        systemctl is-active --quiet "$@" || continue
        curl --silent --fail --max-time 5 --unix-socket "$PANEL" http://panel/health > /dev/null && return 0
    done
    return 1
}
restart() {
    systemctl reset-failed "$1" 2> /dev/null
    systemctl restart "$1"
}

[ -x "$NEW/vuuut-pro" ] || { report failed "The new build is not there."; exit 1; }
report working ""
# Let the page that asked for this be sent.
sleep 2

if [ -n "$DATABASE" ]; then
    COPY=$(dirname "$DATABASE")/tmp/before-$ID.db
    rm -f "$COPY"
    "$OLD/vuuut-pro" copy-db --to "$COPY" || { report failed "The database could not be copied first, so nothing was changed."; exit 1; }
fi

point "$NEW"
restart vuuut-agent
restart vuuut-panel
# The public ports last, and only when the new build has shown that it runs:
# until then the old edge goes on serving every site.
if well vuuut-agent vuuut-panel; then
    restart vuuut-edge
    if well vuuut-agent vuuut-panel vuuut-edge; then
        [ -n "$COPY" ] && rm -f "$COPY"
        report done ""
        exit 0
    fi
fi

# Back, database included: the new build may have changed its tables.
WHY=$(journalctl --unit=vuuut-agent --unit=vuuut-panel --unit=vuuut-edge --since "-3min" --output=cat --no-pager 2>/dev/null \
    | grep -iE 'error|panicked|configuration:|database:' | tail -1 | tr -d '"\\' | sed 's/\x1b\[[0-9;]*m//g' | cut -c1-300)
systemctl stop vuuut-panel vuuut-agent
# It has the database open. Visitors who come in this second wait in line.
systemctl stop vuuut-edge
if [ -n "$COPY" ]; then
    rm -f "$DATABASE-wal" "$DATABASE-shm"
    chown --reference="$DATABASE" "$COPY"
    mv "$COPY" "$DATABASE"
fi
point "$OLD"
systemctl reset-failed vuuut-agent vuuut-panel vuuut-edge 2> /dev/null
systemctl start vuuut-edge vuuut-agent vuuut-panel
if well vuuut-agent vuuut-panel vuuut-edge; then
    report failed "The new version did not start, so the one before it is back. ${WHY:-The journal of vuuut-agent, vuuut-panel and vuuut-edge says more.}"
else
    report failed "The new version did not start, and the one before it does not either. Look at: journalctl -u vuuut-agent -u vuuut-panel -u vuuut-edge"
fi
exit 1
