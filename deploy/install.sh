#!/bin/bash
# Set Vuuut Pro up on a server with systemd: three services, and every site
# with a user, a memory limit and a share of the processor of its own.
#
#   sudo deploy/install.sh --run /opt/vuuut-pro/run --binary target/release/vuuut-pro
#
# --run     the deployment folder, the one with pro.json in it
# --binary  the built program (default: target/release/vuuut-pro here)
# --user    the user the panel and the edge run as (default: vuuut)
# --cms     the checkout of the CMS, for building on this server (optional)
#
# Can be run again, also over an installation with the single vuuut-pro
# service: that one is stopped and its data is kept.
set -euo pipefail

SOURCE=$(cd "$(dirname "$0")/.." && pwd)
RUN= BINARY=$SOURCE/target/release/vuuut-pro RUN_USER=vuuut CMS=$SOURCE/../vuuut
while [ $# -gt 0 ]; do
    case $1 in
        --run) RUN=$2 ;;
        --binary) BINARY=$2 ;;
        --user) RUN_USER=$2 ;;
        --cms) CMS=$2 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift 2
done
say() { echo "==> $*"; }
stop() { echo "$*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || stop "Run this as root."
[ -d /run/systemd/system ] || stop "This server does not run systemd."
[ "$(stat -fc %T /sys/fs/cgroup)" = cgroup2fs ] || stop "Limits need cgroup v2, which this server does not have."
[ -n "$RUN" ] && [ -f "$RUN/pro.json" ] || stop "--run is the folder with pro.json in it. Make one with: vuuut-pro setup"
[ -x "$BINARY" ] || stop "$BINARY is not there. Build it with: cargo build --release"
command -v python3 > /dev/null || stop "python3 is needed to change pro.json."
RUN=$(cd "$RUN" && pwd)
BINARY=$(readlink -f "$BINARY")
[ -d "$CMS" ] && CMS=$(cd "$CMS" && pwd)

if systemctl is-active --quiet vuuut-pro 2>/dev/null; then
    say "Stopping the single service. The sites are away until this is done."
    systemctl disable --now vuuut-pro
fi

id "$RUN_USER" > /dev/null 2>&1 || {
    say "Adding the user $RUN_USER"
    useradd --system --no-create-home --home-dir "$RUN" --shell /usr/sbin/nologin "$RUN_USER"
}

DATA=$RUN/data
mkdir -p "$DATA/versions/first"
say "Giving $DATA to $RUN_USER"
# The sites' folders are their own; the agent sees to those.
chown "$RUN_USER:$RUN_USER" "$DATA"
find "$DATA" -mindepth 1 -maxdepth 1 ! -name tenants ! -name versions -exec chown -R "$RUN_USER:$RUN_USER" {} +
chmod 750 "$DATA"
chown "root:$RUN_USER" "$RUN"/pro*.json
chmod 640 "$RUN"/pro*.json

if [ ! -L "$DATA/platform" ]; then
    say "Keeping this build as the first version"
    install -m 755 "$BINARY" "$DATA/versions/first/vuuut-pro"
    ln -sfn versions/first "$DATA/platform"
fi

say "Keeping sites apart (tenants.isolation)"
python3 - "$RUN/pro.json" <<'PY'
import json, sys
path = sys.argv[1]
config = json.load(open(path))
config.setdefault("tenants", {})["isolation"] = "systemd"
with open(path, "r+") as f:
    json.dump(config, f, indent=2)
    f.truncate()
PY

say "Writing the services"
for unit in "$SOURCE"/deploy/systemd/*; do
    sed -e "s|@RUN@|$RUN|g" -e "s|@USER@|$RUN_USER|g" -e "s|@SOURCE@|$SOURCE|g" -e "s|@CMS@|$CMS|g" "$unit" \
        > "/etc/systemd/system/$(basename "$unit")"
done
read -r HTTPS HTTP <<< "$(python3 - "$RUN/pro.json" <<'PY'
import json, sys
c = json.load(open(sys.argv[1]))
s, tls = c.get("server", {}), c.get("ssl", {}).get("enabled", False)
print(s.get("port") or (443 if tls else 8080), s.get("httpPort", 80) if tls else 0)
PY
)"
{
    echo "[Unit]"; echo "Description=Public ports of Vuuut Pro"; echo
    echo "[Socket]"; echo "ListenStream=0.0.0.0:$HTTPS"
    [ "$HTTP" -gt 0 ] && echo "ListenStream=0.0.0.0:$HTTP"
    echo "Service=vuuut-edge.service"; echo "Backlog=4096"; echo "NoDelay=true"; echo
    echo "[Install]"; echo "WantedBy=sockets.target"
} > /etc/systemd/system/vuuut-edge.socket

systemctl daemon-reload
systemctl enable --quiet vuuut-agent vuuut-panel vuuut-edge vuuut-edge.socket vuuut-update.path
systemctl restart vuuut-agent
systemctl restart vuuut-panel
systemctl restart vuuut-edge.socket vuuut-edge
systemctl restart vuuut-update.path

for _ in $(seq 60); do
    sleep 1
    curl --silent --fail --max-time 5 --unix-socket "$DATA/run/panel.sock" http://panel/health > /dev/null && {
        say "Vuuut Pro is up. Each site starts on its next visit, as a user of its own."
        exit 0
    }
done
stop "It did not come up within a minute. Look at: journalctl -u vuuut-agent -u vuuut-panel -u vuuut-edge"
