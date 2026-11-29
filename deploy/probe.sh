#!/bin/sh
# Read-only check of a server, run over SSH as the connecting user. Prints key=value lines.
# Used before installing (preflight) and afterwards for status.
os() { . /etc/os-release 2>/dev/null && eval "echo \$$1"; }
SUDO=""; [ "$(id -u)" = 0 ] || SUDO="sudo -n"
echo "os=$(os ID) $(os VERSION_ID)"
echo "pretty=$(os PRETTY_NAME)"
echo "arch=$(uname -m)"
echo "cpus=$(nproc 2>/dev/null)"
echo "mem_mb=$(awk '/MemTotal/ {print int($2/1024)}' /proc/meminfo 2>/dev/null)"
echo "swap_mb=$(awk '/SwapTotal/ {print int($2/1024)}' /proc/meminfo 2>/dev/null)"
echo "disk_mb=$(df -Pm / 2>/dev/null | awk 'NR==2 {print $4}')"
echo "root=$([ "$(id -u)" = 0 ] && echo 1 || echo 0)"
echo "sudo=$(sudo -n true 2>/dev/null && echo 1 || echo 0)"
echo "docker=$(docker --version 2>/dev/null | sed 's/Docker version \([^,]*\).*/\1/')"
echo "compose=$(docker compose version --short 2>/dev/null)"
echo "dockerd=$(systemctl is-active docker 2>/dev/null)"
echo "https=$(curl -s -o /dev/null -w '%{http_code}' --max-time 8 https://ghcr.io/v2/ 2>/dev/null)"
echo "llm=$(curl -s -o /dev/null -w '%{http_code}' --max-time 8 https://api.anthropic.com/ 2>/dev/null)"
echo "hostkey=$(ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub 2>/dev/null | awk '{print $2}')"
echo "installed=$([ -f /opt/threadrun/compose.yaml ] && echo 1 || echo 0)"
echo "service=$(systemctl is-active threadrun 2>/dev/null)"
echo "health=$(curl -fsS --max-time 3 http://127.0.0.1:8787/healthz 2>/dev/null)"
echo "sandboxes=$($SUDO docker ps -q --filter label=threadrun=1 2>/dev/null | wc -l | tr -d ' ')"
echo "images=$($SUDO docker image ls --format '{{.Repository}}:{{.Tag}}' 2>/dev/null | grep -E 'threadrun-(server|sandbox)' | tr '\n' ' ')"
# What the read-only toolchain cache actually holds, not the list the last install wrote: a failed apply leaves the
# environment alone, and the card must then offer "Apply toolchains" again.
echo "toolchains=$($SUDO sh -c 'p=$(docker volume inspect -f "{{.Mountpoint}}" threadrun-toolchains 2>/dev/null) && [ -n "$p" ] && ls -A "$p" 2>/dev/null' | tr '\n' ',')"
echo "phone=$($SUDO sed -n 's/^THREADRUN_PHONE_URL=//p' /etc/threadrun/runner.env 2>/dev/null)"
echo "uptime=$(cut -d. -f1 /proc/uptime 2>/dev/null)"
