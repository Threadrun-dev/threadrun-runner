#!/usr/bin/env bash
# Recovers a runner whose install broke: a failed update, a full disk or a crash loop. The app runs this and then
# the installer again, so this only has to stop the crash loop and free disk. Threads, their files, archives and the
# current runner's images are never touched, so the reinstall doesn't have to download them again.
set -u
# shellcheck disable=SC1091
. /etc/threadrun/runner.env 2>/dev/null || true
free_mb() { df -Pm / 2>/dev/null | awk 'NR==2 {print $4}'; }
say() { echo "==> $*"; }
before=$(free_mb)

# The current runner's images: the server, the sandbox, and a toolchain image per language it carries.
toolchain_image() {
  case "${THREADRUN_SANDBOX_IMAGE:-}" in
    */*) echo "${THREADRUN_SANDBOX_IMAGE%/*}/threadrun-toolchain-$1:${THREADRUN_SANDBOX_IMAGE##*:}" ;;
    *) echo "threadrun-toolchain-$1:${THREADRUN_SANDBOX_IMAGE##*:}" ;;
  esac
}
keep_image() {
  [ -n "${THREADRUN_SERVER_IMAGE:-}" ] && [ "$1" = "${THREADRUN_SERVER_IMAGE}" ] && return 0
  [ -n "${THREADRUN_SANDBOX_IMAGE:-}" ] && [ "$1" = "${THREADRUN_SANDBOX_IMAGE}" ] && return 0
  for lang in $(echo "${THREADRUN_TOOLCHAINS:-}" | tr ',' ' '); do
    [ -n "$lang" ] && [ "$1" = "$(toolchain_image "$lang")" ] && return 0
  done
  return 1
}

say "Stop the runner"
systemctl stop threadrun >/dev/null 2>&1 || true
# Sandboxes write too: pause the running ones (their next message resumes them) so nothing writes under the repair.
running=$(docker ps -q --filter label=threadrun=1 --filter status=running 2>/dev/null)
if [ -n "$running" ]; then
  docker pause $running >/dev/null 2>&1 || true
  echo "   paused $(echo "$running" | wc -w | tr -d ' ') working sandbox(es); they resume with their next message"
fi

say "Remove earlier versions and abandoned downloads"
# Every image this runner doesn't need. Docker refuses one an existing container uses, so a sandbox and the model
# host keep theirs; the control plane's own image stays because its container still exists.
for img in $(docker images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null | grep -v '<none>'); do
  keep_image "$img" || docker image rm "$img" >/dev/null 2>&1 || true
done
docker image prune -f >/dev/null 2>&1 || true
docker network prune -f >/dev/null 2>&1 || true
# Volumes nothing uses, except the ones Threadrun keeps: a thread's workspace (`tr-*`) and its database hold work
# even when no container runs.
for v in $(docker volume ls -qf dangling=true 2>/dev/null); do
  case "$v" in
    tr-*|threadrun_server-data|threadrun-toolchains|threadrun_phone-data|threadrun_ollama-models) ;;
    *) docker volume rm "$v" >/dev/null 2>&1 || true ;;
  esac
done
# The optional model host is several gigabytes, and only useful while local models are on. With them off, its image
# and anything it downloaded go too.
if [ -z "${THREADRUN_OLLAMA_URL:-}" ]; then
  docker rm -f threadrun-ollama-1 >/dev/null 2>&1 || true
  docker image rm ollama/ollama:latest >/dev/null 2>&1 || true
  docker volume rm threadrun_ollama-models >/dev/null 2>&1 || true
else
  # With local models on, a download that was interrupted left partial blobs nothing will finish using.
  docker image inspect ollama/ollama:latest >/dev/null 2>&1 \
    && docker run --rm -v threadrun_ollama-models:/root/.ollama --entrypoint sh ollama/ollama \
       -c 'rm -f /root/.ollama/models/blobs/*-partial*' >/dev/null 2>&1 || true
fi

say "Clear build caches, package downloads and old logs"
docker builder prune -af >/dev/null 2>&1 || true
command -v apt-get >/dev/null 2>&1 && apt-get clean >/dev/null 2>&1 || true
journalctl --vacuum-size=20M >/dev/null 2>&1 || true
rm -f /var/log/threadrun-install.log

# A pull that ran out of disk leaves the layers it downloaded and half-extracted in containerd. No image references
# them, so the image commands above can't see them and only containerd's collector frees them, usually after a
# restart. When space is still short, restart it with a clean ingest, let it settle, and prune again.
free=$(free_mb)
if [ -n "$free" ] && [ "$free" -lt 3072 ]; then
  say "Reclaim the downloads an interrupted update left"
  systemctl stop docker.socket docker containerd >/dev/null 2>&1 || true
  rm -rf /var/lib/containerd/io.containerd.content.v1.content/ingest/* \
         /var/lib/docker/containerd/daemon/io.containerd.content.v1.content/ingest/* \
         /var/lib/docker/tmp/* 2>/dev/null || true
  systemctl start containerd >/dev/null 2>&1 || true
  systemctl start docker >/dev/null 2>&1 || true
  for _ in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
  # Give the collector time to remove what the restart made unreachable, then prune once more.
  sleep 20
  docker image prune -af >/dev/null 2>&1 || true
  docker builder prune -af >/dev/null 2>&1 || true
  store=$(du -xsm /var/lib/containerd 2>/dev/null | awk '{print $1}')
  [ -z "${store:-}" ] || echo "   containerd's store is $store MB"
fi

now=$(free_mb)
freed=0
[ -z "${before:-}" ] || [ -z "$now" ] || freed=$((now - before))
say "Freed $freed MB: ${now:-?} MB free now"
# The installer follows in the same session and must run even if a step above found nothing to free.
true
