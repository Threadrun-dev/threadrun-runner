#!/usr/bin/env bash
# Frees disk and memory on a Threadrun server. Threads, their files and the current runner are never touched.
# Run as root (the desktop app runs it over SSH). Prints what it did, then "Freed <MB>".
set -u
free_mb() { df -Pm / | awk 'NR==2 {print $4}'; }
before=$(free_mb)
# shellcheck disable=SC1091
. /etc/threadrun/runner.env 2>/dev/null || true

# The current runner's images: the server, the sandbox, and a toolchain image per language it carries. A
# toolchain image sits next to the sandbox image when it names a registry, otherwise under a local name.
toolchain_image() {
  case "${THREADRUN_SANDBOX_IMAGE:-}" in
    */*) echo "${THREADRUN_SANDBOX_IMAGE%/*}/threadrun-toolchain-$1:${THREADRUN_SANDBOX_IMAGE##*:}" ;;
    *) echo "threadrun-toolchain-$1:${THREADRUN_SANDBOX_IMAGE##*:}" ;;
  esac
}
keep_image() {
  [ "$1" = "${THREADRUN_SERVER_IMAGE:-}" ] || [ "$1" = "${THREADRUN_SANDBOX_IMAGE:-}" ] && return 0
  for lang in $(echo "${THREADRUN_TOOLCHAINS:-}" | tr ',' ' '); do
    [ -n "$lang" ] && [ "$1" = "$(toolchain_image "$lang")" ] && return 0
  done
  return 1
}

# Earlier versions of the runner. One a stopped sandbox still uses stays (Docker refuses), and goes once the
# sandbox moves to the current version when it wakes, or is archived.
n=0
for img in $(docker images --format '{{.Repository}}:{{.Tag}}' | grep -E '/threadrun-(server|sandbox|toolchain-[a-z]+):'); do
  keep_image "$img" || { docker rmi "$img" >/dev/null 2>&1 && n=$((n + 1)); }
done
docker image prune -f >/dev/null 2>&1
[ "$n" = 0 ] || echo "Removed $n earlier runner image(s)"

# Orphaned Docker data: networks no container is attached to, and volumes nothing uses except the ones Threadrun
# keeps. A thread's workspace (`tr-*`) and its database stay even when no container is running: they hold work.
docker network prune -f >/dev/null 2>&1 || true
for v in $(docker volume ls -qf dangling=true 2>/dev/null); do
  case "$v" in
    tr-*|threadrun_server-data|threadrun-toolchains|threadrun_phone-data|threadrun_ollama-models) ;;
    *) docker volume rm "$v" >/dev/null 2>&1 && echo "Removed an unused volume" ;;
  esac
done

# The local model host is optional and its image is several gigabytes. Without local models turned on it serves
# nothing, and a download that never fit is the first thing to reclaim. Downloaded models go with it.
if [ -z "${THREADRUN_OLLAMA_URL:-}" ]; then
  docker rm -f threadrun-ollama-1 >/dev/null 2>&1 && echo "Removed the idle local model host"
  docker image rm ollama/ollama:latest >/dev/null 2>&1 && echo "Removed the local model host image"
  docker volume rm threadrun_ollama-models >/dev/null 2>&1 && echo "Removed the local model host's downloads"
fi

if command -v apt-get >/dev/null; then
  apt-get clean && echo "Emptied the package download cache"
fi
journalctl --vacuum-size=50M >/dev/null 2>&1 && echo "Trimmed system logs to 50 MB"

# Multipath is for servers attached to storage networks; cloud servers have one plain disk.
if systemctl is-active -q multipathd 2>/dev/null && [ -z "$(multipath -l 2>/dev/null)" ]; then
  systemctl disable --now multipathd.socket multipathd >/dev/null 2>&1 && echo "Turned off multipathd (unused here; frees about 25 MB of memory)"
fi

echo "Freed $(( $(free_mb) - before )) MB"
