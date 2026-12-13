#!/usr/bin/env bash
# Removes everything the Threadrun installer created. Docker itself stays installed.
# TR_PURGE=1 also deletes thread data (the control plane's database, workspaces, archives) and Threadrun images.
set -uo pipefail
[ "$(id -u)" = 0 ] || { echo "!! Run as root (sudo)."; exit 1; }
say() { echo "==> $*"; }
COMPOSE="docker compose -p threadrun -f /opt/threadrun/compose.yaml --env-file /etc/threadrun/runner.env"

say "Stop the runner service"
systemctl disable --now threadrun >/dev/null 2>&1 || true
# The model host is optional, so the compose project skips it without its profile: remove it first so its network
# goes with everything else.
docker rm -f threadrun-ollama-1 >/dev/null 2>&1 || true
[ -f /opt/threadrun/compose.yaml ] && $COMPOSE down --remove-orphans >/dev/null 2>&1 || true

docker rm -f threadrun-phone-1 >/dev/null 2>&1 || true
if [ -f /etc/threadrun/ufw-phone ]; then
  ufw delete allow 80/tcp >/dev/null 2>&1; ufw delete allow 443/tcp >/dev/null 2>&1
fi

say "Remove sandboxes and their networks"
docker ps -aq --filter label=threadrun=1 | xargs -r docker rm -f >/dev/null
docker network ls -q --filter label=threadrun=1 | xargs -r docker network rm >/dev/null

if [ "${TR_PURGE:-0}" = 1 ]; then
  say "Delete thread data and images"
  docker volume ls -q | grep -E '^(threadrun_server-data|threadrun_phone-data|threadrun-toolchains|threadrun_ollama-models|tr-[0-9a-f]+)$' | xargs -r docker volume rm >/dev/null
  docker image ls --format '{{.Repository}}:{{.Tag}}' | grep -E '(^|/)threadrun-(server|sandbox|toolchain-[a-z]+):' | xargs -r docker image rm >/dev/null
  docker image rm tecnativa/docker-socket-proxy:latest caddy:2-alpine ollama/ollama:latest >/dev/null 2>&1 || true
else
  echo "   kept: thread data (Docker volumes threadrun_server-data, tr-* and any downloaded models) and images"
fi

if [ -f /var/lib/threadrun-swap ]; then
  say "Remove the swap file Threadrun added"
  swapoff /swapfile 2>/dev/null; rm -f /swapfile /var/lib/threadrun-swap
  sed -i '\#^/swapfile #d' /etc/fstab
fi

say "Remove the service, files and user"
rm -f /etc/systemd/system/threadrun.service
systemctl daemon-reload
rm -rf /etc/threadrun /opt/threadrun /var/log/threadrun-install.log
userdel threadrun >/dev/null 2>&1 || true
echo "==> Done. Docker is still installed (remove it with: apt-get purge docker-ce docker-ce-cli containerd.io docker-compose-plugin)."
