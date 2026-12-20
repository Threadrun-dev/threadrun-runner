#!/usr/bin/env bash
# Installs (or updates) the Threadrun runner on an Ubuntu 22.04/24.04 server. Idempotent: run it again to resume
# after a failure or to update. The desktop app pipes it over SSH with these variables set:
#   TR_TOKEN          client token (the desktop keeps a copy in its keychain)
#   TR_NAME           runner name shown in the app
#   TR_SERVER_IMAGE   control-plane image;  TR_SANDBOX_IMAGE  per-thread sandbox image
#   TR_COMPOSE_B64    docker/runtime.yaml;  TR_UNINSTALL_B64  deploy/uninstall.sh
#   TR_REGISTRY_TOKEN optional: read-only token to pull private images (used once, never stored)
#   TR_ONLY_DOCKER    1 = stop after installing Docker
#   TR_SWAP_MB        add a swap file of this size when the server has none (small servers)
#   TR_POOL_SIZE, TR_SLEEP_SECS  warm sandboxes kept idle, and idle seconds before a sandbox is stopped
#   TR_WAIT_IDLE_SECS optional: longest wait for working agents before restarting the runner (default 0 = no limit)
# Lines starting with "==> " are steps, "!! " errors; everything else goes to /var/log/threadrun-install.log.
set -Eeuo pipefail
LOG=/var/log/threadrun-install.log
STEP=preflight
trap 'echo "!! Step \"$STEP\" failed. Nothing after it was changed; run the installer again to resume."; tail -n 15 "$LOG" 2>/dev/null | sed "s/^/   /"' ERR
step() { STEP="$1"; echo "==> $1"; }
fail() { echo "!! $*"; exit 1; }
quiet() { "$@" >>"$LOG" 2>&1; }

[ "$(id -u)" = 0 ] || fail "The installer needs root (connect as root, or as a user with passwordless sudo)."
: "${TR_TOKEN:?}" "${TR_SERVER_IMAGE:?}" "${TR_SANDBOX_IMAGE:?}" "${TR_COMPOSE_B64:?}" "${TR_UNINSTALL_B64:?}"
. /etc/os-release
case "$ID:$VERSION_ID" in
  ubuntu:22.04|ubuntu:24.04) ;;
  *) [ "${TR_ANY_OS:-}" = 1 ] || fail "Ubuntu 22.04 or 24.04 is required (found $PRETTY_NAME)." ;;
esac
# The published images are built for x86_64 and arm64 (TR_ANY_ARCH=1 for self-built images of other platforms).
case "$(uname -m)" in x86_64 | aarch64 | arm64) ;; *) [ "${TR_ANY_ARCH:-}" = 1 ] ||
  fail "An x86_64 (amd64) or arm64 server is required (found $(uname -m))." ;; esac
: >"$LOG"; chmod 600 "$LOG"

if [ -n "${TR_SWAP_MB:-}" ] && [ -z "$(swapon --noheadings --show 2>/dev/null)" ]; then
  step "Add a ${TR_SWAP_MB} MB swap file"
  fallocate -l "${TR_SWAP_MB}M" /swapfile 2>>"$LOG" || dd if=/dev/zero of=/swapfile bs=1M count="$TR_SWAP_MB" status=none
  chmod 600 /swapfile
  quiet mkswap /swapfile
  swapon /swapfile
  grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >>/etc/fstab
  # Remembered so uninstalling removes only a swap file Threadrun added.
  touch /var/lib/threadrun-swap
fi

# Compressed swap in RAM (zram) ranks above the disk swap, so the disk is only used once it is full. Half the memory,
# lz4. Where the kernel has no zram, the install goes on without it.
step "Add compressed memory swap (zram)"
zram_mb=$(awk '/MemTotal/ {print int($2 / 2048)}' /proc/meminfo)
if swapon --noheadings --show=NAME 2>/dev/null | grep -q zram; then
  echo "   already on"
elif modprobe zram 2>>"$LOG"; then
  cat >/etc/systemd/system/threadrun-zram.service <<EOF
[Unit]
Description=Threadrun compressed memory swap
DefaultDependencies=no
After=local-fs.target
Before=swap.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'modprobe zram && echo lz4 > /sys/block/zram0/comp_algorithm && echo ${zram_mb}M > /sys/block/zram0/disksize && mkswap /dev/zram0 && swapon -p 100 /dev/zram0'
ExecStop=/bin/sh -c 'swapoff /dev/zram0; echo 1 > /sys/block/zram0/reset'

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  if quiet systemctl enable --now threadrun-zram.service; then
    echo "   ${zram_mb} MB of compressed swap"
  else
    echo "   zram didn't start on this kernel: skipped"
  fi
else
  echo "   this kernel has no zram: skipped"
fi

step "Install Docker"
if ! command -v docker >/dev/null || ! docker compose version >/dev/null 2>&1; then
  export DEBIAN_FRONTEND=noninteractive
  quiet apt-get update -q
  quiet apt-get install -yq ca-certificates curl
  install -m 0755 -d /etc/apt/keyrings
  quiet curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
  chmod a+r /etc/apt/keyrings/docker.asc
  echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu ${UBUNTU_CODENAME:-$VERSION_CODENAME} stable" \
    >/etc/apt/sources.list.d/docker.list
  quiet apt-get update -q
  quiet apt-get install -yq docker-ce docker-ce-cli containerd.io docker-compose-plugin
  echo "   Docker $(docker --version | sed 's/Docker version \([^,]*\).*/\1/') installed"
else
  echo "   Docker $(docker --version | sed 's/Docker version \([^,]*\).*/\1/') already installed"
fi
quiet systemctl enable --now docker

# Without this, a build that exhausts memory and swap stalls the whole machine (SSH included) before the kernel's own
# OOM killer acts. earlyoom kills the largest process first (a sandbox's compiler, say) once free memory and swap
# both run low. Process names are cut to 15 characters, so the patterns match prefixes.
step "Keep the server responsive when memory runs out"
if quiet apt-get install -yq earlyoom && quiet systemctl enable --now earlyoom; then
  cat >/etc/default/earlyoom <<'EOF'
EARLYOOM_ARGS="-m 10 -s 10 --avoid '^(sshd|dockerd|containerd|threadrun-serve|earlyoom)$'"
EOF
  quiet systemctl restart earlyoom
  echo "   earlyoom stops the largest process when memory and swap run low"
else
  echo "   earlyoom didn't install: the server can stall under memory pressure"
fi
# The kernel's OOM killer should pick the agents' processes before the SSH and Docker daemons. Takes effect at the
# next start of each service.
for unit in ssh docker; do
  mkdir -p "/etc/systemd/system/$unit.service.d"
  printf '[Service]\nOOMScoreAdjust=-500\n' >"/etc/systemd/system/$unit.service.d/threadrun-oom.conf"
done
quiet systemctl daemon-reload
# The app copies images from the user's computer between this step and the rest.
[ "${TR_ONLY_DOCKER:-}" = 1 ] && exit 0

step "Create the threadrun system user"
id threadrun >/dev/null 2>&1 || quiet useradd --system --home-dir /opt/threadrun --shell /usr/sbin/nologin threadrun
# Docker access is root-equivalent on this host; the user has no password, no shell and no sudo.
quiet usermod -aG docker threadrun

step "Install the runner"
install -d -m 0755 -o threadrun -g threadrun /opt/threadrun /opt/threadrun/.docker
echo "$TR_COMPOSE_B64" | base64 -d >/opt/threadrun/compose.yaml
echo "$TR_UNINSTALL_B64" | base64 -d >/opt/threadrun/uninstall.sh
chmod 0644 /opt/threadrun/compose.yaml; chmod 0755 /opt/threadrun/uninstall.sh
install -d -m 0750 -o root -g threadrun /etc/threadrun
# Phone access settings survive reinstalls and updates.
KEEP=$(grep -E '^(COMPOSE_PROFILES|THREADRUN_PHONE_URL|THREADRUN_PHONE_DOMAIN)=' /etc/threadrun/runner.env 2>/dev/null || true)
# Local models stay off unless this runner already had the model host on, or the app asks for it with TR_MODELS.
# The file only exists after a first install: reading it must not fail a fresh one (pipefail turns a missing file
# in a pipeline into an error that aborts the installer).
OLD_OLLAMA_URL=
if [ -f /etc/threadrun/runner.env ]; then
  OLD_OLLAMA_URL=$(sed -n 's/^THREADRUN_OLLAMA_URL=//p' /etc/threadrun/runner.env)
fi

step "Configure the systemd service"
COMPOSE="/usr/bin/docker compose -p threadrun -f /opt/threadrun/compose.yaml --env-file /etc/threadrun/runner.env"
cat >/etc/systemd/system/threadrun.service <<EOF
[Unit]
Description=Threadrun runner (control plane and sandboxes)
After=docker.service network-online.target
Requires=docker.service
Wants=network-online.target

[Service]
User=threadrun
Group=threadrun
WorkingDirectory=/opt/threadrun
Environment=HOME=/opt/threadrun DOCKER_CONFIG=/opt/threadrun/.docker
ExecStart=$COMPOSE up --remove-orphans
ExecStop=$COMPOSE stop
Restart=on-failure
RestartSec=5
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
EOF
quiet systemctl daemon-reload

# The published image for a language: same registry and tag as the sandbox image. A local image name
# (`threadrun-sandbox:dev`) has no registry, so its toolchain images are plain `threadrun-toolchain-<lang>:<tag>`.
toolchain_image() {
  case "$TR_SANDBOX_IMAGE" in
    */*) echo "${TR_SANDBOX_IMAGE%/*}/threadrun-toolchain-$1:${TR_SANDBOX_IMAGE##*:}" ;;
    *) echo "threadrun-toolchain-$1:${TR_SANDBOX_IMAGE##*:}" ;;
  esac
}
# Whether an image is one this version runs: the server, the sandbox, or a toolchain it carries.
current_image() {
  [ "$1" = "$TR_SERVER_IMAGE" ] || [ "$1" = "$TR_SANDBOX_IMAGE" ] && return 0
  for lang in $(echo "${TR_TOOLCHAINS:-}" | tr ',' ' '); do
    [ -n "$lang" ] && [ "$1" = "$(toolchain_image "$lang")" ] && return 0
  done
  return 1
}
# Toolchain images are packages of their own: they can be private even when the server and sandbox are public, so
# use the app's registry token when a plain pull fails.
pull_image() {
  quiet docker pull "$1" && return 0
  [ -n "${TR_REGISTRY_TOKEN:-}" ] || return 1
  tmp=$(mktemp -d)
  if echo "$TR_REGISTRY_TOKEN" | DOCKER_CONFIG=$tmp quiet docker login "${1%%/*}" -u threadrun --password-stdin \
    && DOCKER_CONFIG=$tmp quiet docker pull "$1"; then
    rm -rf "$tmp"; return 0
  fi
  rm -rf "$tmp"; return 1
}

step "Pull the sandbox image"
# The local model host is opt-in: images a runner without local models carries are gigabytes nothing needs, and an
# image left by an update that ran out of disk is the first thing to reclaim before pulling the new version.
# Turning local models off removes the host, its image and anything it downloaded, before anything else is pulled.
if [ "${TR_MODELS:-}" = 0 ] || { [ -z "${TR_MODELS:-}" ] && [ -z "${OLD_OLLAMA_URL}" ]; }; then
  docker rm -f threadrun-ollama-1 >/dev/null 2>&1 || true
  docker image rm ollama/ollama:latest >/dev/null 2>&1 || true
  docker volume rm threadrun_ollama-models >/dev/null 2>&1 || true
fi
# Make room first: earlier versions no container uses take gigabytes. `docker rmi` refuses images a container still
# uses (the running control plane, a stopped sandbox), so those stay until the update has replaced them.
for img in $(docker images --format '{{.Repository}}:{{.Tag}}' | grep -E '/threadrun-(server|sandbox|toolchain-[a-z]+):'); do
  current_image "$img" || docker rmi "$img" >/dev/null 2>&1 || true
done
# An update should not need anyone to press Clean up first: reclaim what earlier versions, failed downloads and
# unused networks left. Only unused things go; a thread's workspace (`tr-*`), the database and the toolchain cache
# stay, and so does anything a container still uses.
docker image prune -f >/dev/null 2>&1 || true
docker builder prune -af >/dev/null 2>&1 || true
docker network prune -f >/dev/null 2>&1 || true
for v in $(docker volume ls -qf dangling=true 2>/dev/null); do
  case "$v" in
    tr-*|threadrun_server-data|threadrun-toolchains|threadrun_phone-data|threadrun_ollama-models) ;;
    *) docker volume rm "$v" >/dev/null 2>&1 || true ;;
  esac
done
command -v apt-get >/dev/null 2>&1 && apt-get clean >/dev/null 2>&1 || true
journalctl --vacuum-size=20M >/dev/null 2>&1 || true
free_mb=$(df -Pm /var/lib/docker 2>/dev/null | awk 'NR==2 {print $4}' || true)
need=3072
for lang in $(echo "${TR_TOOLCHAINS:-}" | tr ',' ' '); do [ -n "$lang" ] && need=$((need + 1400)); done
if [ -n "$free_mb" ] && [ "$free_mb" -lt 3072 ]; then
  # A pull that ran out of disk leaves layers in containerd that no image lists and only its collector frees; that
  # needs the daemon stopped. Skip while an agent works, since that would cut its turn, and let Repair handle it.
  busy=$(curl -fsS --max-time 3 http://127.0.0.1:8787/healthz/busy 2>/dev/null) || busy=0
  case "$busy" in ''|*[!0-9]*) busy=0 ;; esac
  if [ "$busy" = 0 ]; then
    echo "   only ${free_mb} MB free: reclaiming what interrupted downloads left"
    systemctl stop docker.socket docker containerd >/dev/null 2>&1 || true
    rm -rf /var/lib/containerd/io.containerd.content.v1.content/ingest/* \
           /var/lib/docker/containerd/daemon/io.containerd.content.v1.content/ingest/* \
           /var/lib/docker/tmp/* 2>/dev/null || true
    systemctl start containerd >/dev/null 2>&1 || true
    systemctl start docker >/dev/null 2>&1 || true
    for _ in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
    sleep 10
    docker image prune -af >/dev/null 2>&1 || true
    free_mb=$(df -Pm /var/lib/docker 2>/dev/null | awk 'NR==2 {print $4}' || true)
  fi
fi
if [ -n "$free_mb" ] && [ "$free_mb" -lt "$need" ] && ! docker image inspect "$TR_SANDBOX_IMAGE" >/dev/null 2>&1; then
  echo "   only ${free_mb} MB free; the images need about $((need / 1024)) GB while they unpack. Press Clean up on the server's card, or free disk space, then update again."
fi
for img in "$TR_SERVER_IMAGE" "$TR_SANDBOX_IMAGE" tecnativa/docker-socket-proxy:latest; do
  # Images without a registry were copied from the user's computer.
  if [ "${img#*/}" = "$img" ] && docker image inspect "$img" >/dev/null 2>&1; then
    echo "   $img present"; continue
  fi
  # Pulling again is quick when nothing changed, and is how updates arrive.
  echo "   pulling $img"
  quiet docker pull "$img" && continue
  if [ -n "${TR_REGISTRY_TOKEN:-}" ]; then
    # The credential lives in a throwaway config and is deleted right after the pull.
    tmp=$(mktemp -d)
    if echo "$TR_REGISTRY_TOKEN" | DOCKER_CONFIG=$tmp quiet docker login "${img%%/*}" -u threadrun --password-stdin \
      && DOCKER_CONFIG=$tmp quiet docker pull "$img"; then
      rm -rf "$tmp"; continue
    fi
    rm -rf "$tmp"
  fi
  if docker image inspect "$img" >/dev/null 2>&1; then
    echo "   couldn't refresh $img ($(tail -n 1 "$LOG")); keeping the copy already here"; continue
  fi
  fail "Couldn't pull $img: $(tail -n 1 "$LOG"). Publish the images (GitHub Actions → images) and make the packages public, or copy them from a computer with the same architecture."
done

step "Install the toolchains"
# The runner's read-only cache: one copy per language, shared by every sandbox. TR_TOOLCHAINS is the list the app
# passed (empty = none). A toolchain image is a package, not the runner: when there is no room to download one, the
# languages already in the cache stay and the runner still starts, instead of the install failing on a full disk.
volume_sh() { docker run --rm -u 0 --entrypoint sh -v threadrun-toolchains:/out "$TR_SANDBOX_IMAGE" -c "$1"; }
docker volume create threadrun-toolchains >/dev/null 2>&1 || true
for lang in $(echo "${TR_TOOLCHAINS:-}" | tr ',' ' '); do
  [ -n "$lang" ] || continue
  img=$(toolchain_image "$lang")
  if ! docker image inspect "$img" >/dev/null 2>&1; then
    free_mb=$(df -Pm /var/lib/docker 2>/dev/null | awk 'NR==2 {print $4}' || true)
    if [ -n "${free_mb:-}" ] && [ "$free_mb" -lt 3500 ]; then
      echo "   skipping $lang: about 1.4 GB is needed and ${free_mb} MB is free. Apply it again after freeing space."
      continue
    fi
    echo "   pulling $img"
    if ! pull_image "$img"; then
      echo "   couldn't pull $img: $(tail -n 1 "$LOG"); keeping what the cache already has"
      continue
    fi
  fi
  if docker run --rm --entrypoint sh -v threadrun-toolchains:/out "$img" \
       -c "cmp -s /out/$lang/.version /opt/toolchain/.version" >/dev/null 2>&1; then
    echo "   $lang present"
    continue
  fi
  docker run --rm --entrypoint sh -v threadrun-toolchains:/out "$img" \
    -c "rm -rf /out/$lang && mkdir -p /out/$lang && cp -a /opt/toolchain/. /out/$lang/" >/dev/null \
    || fail "Couldn't install the $lang toolchain"
  echo "   $lang installed"
done
for dir in $(volume_sh 'ls -A /out' 2>/dev/null); do
  case ",${TR_TOOLCHAINS:-}," in
    *",$dir,"*) ;;
    *) volume_sh "rm -rf /out/$dir" >/dev/null 2>&1 || true ;;
  esac
done

# Write the runner's environment only after the cache is ready: a failed pull must leave the runner on its previous
# list, so the card says "Not applied" and can try again, instead of claiming toolchains it doesn't have.
step "Save the runner's settings"
umask 077
cat >/etc/threadrun/runner.env <<EOF
THREADRUN_TOKEN=$TR_TOKEN
THREADRUN_NAME=${TR_NAME:-}
THREADRUN_LOCATION=server
THREADRUN_SERVER_IMAGE=$TR_SERVER_IMAGE
THREADRUN_SANDBOX_IMAGE=$TR_SANDBOX_IMAGE
THREADRUN_TOOLCHAINS=${TR_TOOLCHAINS:-}
THREADRUN_POOL_SIZE=${TR_POOL_SIZE:-1}
THREADRUN_SLEEP_SECS=${TR_SLEEP_SECS:-600}
THREADRUN_OLLAMA_URL=
EOF
[ -z "$KEEP" ] || echo "$KEEP" >>/etc/threadrun/runner.env
umask 022
chown root:threadrun /etc/threadrun/runner.env; chmod 0640 /etc/threadrun/runner.env

# The shared open-weight model host is opt-in and its image is several gigabytes: it is downloaded and started only
# when someone picks a local model (TR_MODELS=1), stays as it was on a normal update, and is removed with TR_MODELS=0.
# Its profile keeps it out of the service's own `compose up`, so the runner starts either way.
step "Local models"
models=${TR_MODELS:-}
if [ -z "$models" ]; then
  if [ -n "${OLD_OLLAMA_URL}" ]; then models=1; else models=0; fi
fi
have=
if [ "$models" = 1 ]; then
  docker image inspect ollama/ollama:latest >/dev/null 2>&1 && have=1
  free_mb=$(df -Pm /var/lib/docker 2>/dev/null | awk 'NR==2 {print $4}' || true)
  if [ "${TR_MODELS:-}" = 1 ]; then
    # Someone picked a model: the model host (when it isn't here yet), the model's weights and the runner's reserve
    # must all fit, so a download can never fill the disk as it did before this check existed.
    need_mb=$(( ${TR_MODEL_MB:-0} + 2048 ))
    [ -n "$have" ] || need_mb=$((need_mb + 6144))
    if [ -n "${free_mb:-}" ] && [ "$free_mb" -lt "$need_mb" ]; then
      fail "Local models need about $((need_mb / 1024)) GB free for the model host and this model; ${free_mb} MB is free. Free space on the server, or pick a smaller model."
    fi
  fi
  if [ -z "$have" ] && [ -n "${free_mb:-}" ] && [ "$free_mb" -ge 6144 ]; then
    echo "   downloading the model host (about 5 GB, once)"
    quiet docker pull ollama/ollama:latest && have=1
  fi
  if [ -n "$have" ] \
     && quiet docker compose -p threadrun -f /opt/threadrun/compose.yaml --env-file /etc/threadrun/runner.env \
        --profile models up -d --no-deps ollama; then
    sed -i 's#^THREADRUN_OLLAMA_URL=.*#THREADRUN_OLLAMA_URL=http://ollama:11434#' /etc/threadrun/runner.env
    chown root:threadrun /etc/threadrun/runner.env; chmod 0640 /etc/threadrun/runner.env
    echo "   on"
  elif [ "${TR_MODELS:-}" = 1 ]; then
    fail "The local model host didn't start. Free some disk, then choose the model again."
  else
    echo "   the model host isn't here: local models stay off"
  fi
else
  docker rm -f threadrun-ollama-1 >/dev/null 2>&1 || true
  docker image rm ollama/ollama:latest >/dev/null 2>&1 || true
  docker volume rm threadrun_ollama-models >/dev/null 2>&1 || true
  echo "   off (the model host is downloaded when someone picks a model)"
fi

# Restarting recreates the control plane, the agents' only way to the internet: a working agent's model request
# would fail. So wait until none is working; nothing has been restarted yet, so a dropped SSH connection here is
# harmless. Runners from before /healthz/busy answer 404 and count as idle (the app doesn't start automatic
# updates while it sees agents working). TR_WAIT_IDLE_SECS caps the wait (0 = until they finish).
busy() {
  local n
  n=$(curl -fsS --max-time 3 http://127.0.0.1:8787/healthz/busy 2>/dev/null) || n=0
  case "$n" in ''|*[!0-9]*) n=0 ;; esac
  echo "$n"
}
n=$(busy)
if [ "$n" != 0 ]; then
  step "Wait for working agents to finish"
  limit=${TR_WAIT_IDLE_SECS:-0}; waited=0; shown=
  while [ "$n" != 0 ]; do
    if [ "$n" != "$shown" ] || [ $((waited % 60)) = 0 ]; then
      echo "   waiting for $n working agent(s) to finish"; shown=$n
    fi
    if [ "$limit" -gt 0 ] && [ "$waited" -ge "$limit" ]; then
      echo "   still working after ${limit}s; updating anyway"; break
    fi
    sleep 5; waited=$((waited + 5))
    n=$(busy)
  done
fi

step "Start and register the runner"
quiet systemctl enable threadrun
quiet systemctl restart threadrun

step "Check health (reachable only on 127.0.0.1, through SSH)"
for _ in $(seq 1 60); do
  if out=$(curl -fsS --max-time 2 http://127.0.0.1:8787/healthz 2>/dev/null); then
    echo "   $out"
    # Earlier versions take gigabytes; the old control plane has been replaced by now, so they can go. One a
    # stopped sandbox still uses stays until that sandbox moves to the new version.
    for img in $(docker images --format '{{.Repository}}:{{.Tag}}' | grep -E '/threadrun-(server|sandbox|toolchain-[a-z]+):'); do
      current_image "$img" || docker rmi "$img" >/dev/null 2>&1 || true
    done
    docker image prune -f >/dev/null 2>&1 || true
    echo "==> Done"
    exit 0
  fi
  sleep 2
done
journalctl -u threadrun -n 12 --no-pager | cut -c1-240 | sed 's/^/   /'
fail "The runner didn't become healthy in 2 minutes."
