#!/usr/bin/env bash
# Turns phone access on or off on a server runner (run as root). The desktop app sets:
#   TR_PHONE   on | off
#   TR_DOMAIN  name for the HTTPS certificate, e.g. 203-0-113-10.nip.io or a domain pointing at this server
# On: opens ports 80 and 443 (ufw, if active) and runs Caddy, which gets a Let's Encrypt certificate and serves only
# the phone pages and the team's web app (/app/, WebSockets included). Off: stops Caddy and removes the firewall rules it added.
set -Eeuo pipefail
ENV=/etc/threadrun/runner.env
[ -f "$ENV" ] || { echo "!! The runner isn't installed."; exit 1; }
sed -i '/^COMPOSE_PROFILES=/d;/^THREADRUN_PHONE_URL=/d;/^THREADRUN_PHONE_DOMAIN=/d' "$ENV"
ufw_active() { command -v ufw >/dev/null && ufw status 2>/dev/null | grep -q "Status: active"; }

if [ "${TR_PHONE:-}" = on ]; then
  : "${TR_DOMAIN:?}"
  echo "==> Open ports 80 and 443"
  if ufw_active; then
    ufw allow 80/tcp >/dev/null && ufw allow 443/tcp >/dev/null && touch /etc/threadrun/ufw-phone
    echo "   firewall (ufw) rules added"
  else
    echo "   no firewall on the server; your provider's firewall, if any, must allow 80 and 443"
  fi
  echo "==> Download the HTTPS proxy (Caddy)"
  docker pull -q caddy:2-alpine >/dev/null
  printf 'COMPOSE_PROFILES=phone\nTHREADRUN_PHONE_DOMAIN=%s\nTHREADRUN_PHONE_URL=https://%s\n' "$TR_DOMAIN" "$TR_DOMAIN" >>"$ENV"
  echo "==> Restart the runner"
  systemctl restart threadrun
  echo "==> Get a certificate for $TR_DOMAIN"
  for _ in $(seq 1 45); do
    if curl -fsS --max-time 4 "https://$TR_DOMAIN/healthz" >/dev/null 2>&1; then
      echo "==> Done: https://$TR_DOMAIN"
      exit 0
    fi
    sleep 2
  done
  docker logs --tail 6 threadrun-phone-1 2>&1 | cut -c1-200 | sed 's/^/   /'
  echo "!! https://$TR_DOMAIN didn't answer. Ports 80 and 443 must be reachable from the internet (check your provider's firewall), then try again."
  exit 1
else
  echo "==> Stop phone access"
  docker rm -f threadrun-phone-1 >/dev/null 2>&1 || true
  if [ -f /etc/threadrun/ufw-phone ]; then
    ufw delete allow 80/tcp >/dev/null || true
    ufw delete allow 443/tcp >/dev/null || true
    rm -f /etc/threadrun/ufw-phone
    echo "   firewall rules removed"
  fi
  systemctl restart threadrun
  echo "==> Done"
fi
