#!/usr/bin/env bash
# End-to-end stack against the compose "e2e" profile (fake OCR gateway). Uses dummy
# secrets generated under .e2e/ and high loopback ports; never touches your .env or
# ./secrets.
#
#   scripts/e2e.sh up        build, migrate, create the admin, start everything
#   scripts/e2e.sh verify    check ports, headers, and the first-run steps' results
#   scripts/e2e.sh docs      run the command blocks of docs/operations.md against the stack
#   scripts/e2e.sh test      run the Playwright smoke suite (task 17.1)
#   scripts/e2e.sh down      stop and delete the stack and its volumes
#   scripts/e2e.sh           up, verify, docs, test, then down (what `make e2e` runs)
#
# Safe to run on the host that also runs the real stack: everything is its own compose
# project (OCR_E2E_PROJECT, default ocr-e2e), so containers, volumes, and networks are
# ocr-e2e_*, and `down -v` deletes only those. Images are tagged :e2e, not :local. The
# networks use their own pinned subnets (OCR_E2E_EDGE_SUBNET 172.20.153.0/27,
# OCR_E2E_DATA_SUBNET 172.20.154.0/27); check `ip -4 route` before changing them.
# An exported COMPOSE_FILE / COMPOSE_PROJECT_NAME / COMPOSE_PROFILES is overridden.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
PROJECT=${OCR_E2E_PROJECT:-ocr-e2e}
DEPLOY_PROJECT=$(sed -n 's/^name: *//p' docker-compose.yml)
if [ -z "$PROJECT" ] || [ "$PROJECT" = "$DEPLOY_PROJECT" ]; then
  echo "e2e: refusing project name '$PROJECT': it is the real stack's ($DEPLOY_PROJECT)" >&2
  exit 2
fi
EDGE_SUBNET=${OCR_E2E_EDGE_SUBNET:-172.20.153.0/27}
DATA_SUBNET=${OCR_E2E_DATA_SUBNET:-172.20.154.0/27}
# Every `docker compose` below, and in e2e-test.sh and the docs blocks, sees these.
export OCR_E2E_PROJECT=$PROJECT COMPOSE_PROJECT_NAME=$PROJECT COMPOSE_FILE=$ROOT/docker-compose.yml
unset COMPOSE_PROFILES
E2E=${OCR_E2E_DIR:-$ROOT/.e2e}
HTTPS_PORT=${OCR_E2E_HTTPS_PORT:-18443}
HTTP_PORT=${OCR_E2E_HTTP_PORT:-18080}
ADMIN_USER=e2e-admin
# The suite runs under a path prefix, as it will behind the shared gateway.
BASE_PATH=${OCR_E2E_BASE_PATH:-/intOCR}
ADMIN_PASSWORD_FILE=$E2E/admin_password

export OCR_ENV_FILE=$E2E/e2e.env
export OCR_SECRETS_DIR=$E2E/secrets
compose() { docker compose -p "$PROJECT" -f "$ROOT/docker-compose.yml" --env-file "$E2E/e2e.env" --profile e2e "$@"; }

prepare() {
  mkdir -p "$E2E"
  chmod 700 "$E2E"
  OCR_SECRETS_DIR="$E2E/secrets" scripts/init-secrets.sh --dummy-gateway >/dev/null
  if [ ! -s "$ADMIN_PASSWORD_FILE" ]; then
    (umask 077; printf '%s' "e2e-$(openssl rand -hex 12)-Admin" > "$ADMIN_PASSWORD_FILE")
  fi
  # Read by the container's non-root user through a bind mount; $E2E itself is 0700.
  chmod 644 "$ADMIN_PASSWORD_FILE"
  # Start from the template; later lines win.
  cp .env.example "$E2E/e2e.env"
  cat >> "$E2E/e2e.env" <<ENV

# ---- e2e overrides ----
PUBLIC_ORIGIN=https://localhost:$HTTPS_PORT
OCR_PUBLIC_HOST=localhost
OCR_TLS_MODE=internal
OCR_BIND_IP=127.0.0.1
OCR_HTTP_PORT=$HTTP_PORT
OCR_HTTPS_PORT=$HTTPS_PORT
OCR_GATEWAY_BASE_URL=http://fake-gateway:8080/dev
OCR_GATEWAY_ALLOW_INSECURE=true
OCR_BASE_PATH=$BASE_PATH
OCR_IMAGE_TAG=e2e
OCR_EDGE_SUBNET=$EDGE_SUBNET
OCR_DATA_SUBNET=$DATA_SUBNET
TRUSTED_PROXIES=$EDGE_SUBNET
ENV
}

up() {
  prepare
  compose build
  echo "== 1. migrate"
  compose run --rm migrate
  echo "== 2. create-admin"
  compose run --rm -v "$ADMIN_PASSWORD_FILE:/run/admin_password:ro" backend \
    create-admin --username "$ADMIN_USER" --password-file /run/admin_password
  echo "== 3. check-gateway"
  compose up -d --wait fake-gateway
  compose run --rm backend check-gateway
  echo "== 4. up"
  compose up -d --wait
  compose ps
}

verify() {
  local fail=0
  ok() { echo "  ok    $*"; }
  bad() { echo "  FAIL  $*"; fail=1; }

  echo "== only Caddy publishes ports"
  local published
  published=$(docker ps --filter "label=com.docker.compose.project=$PROJECT" \
    --format '{{.Label "com.docker.compose.service"}} {{.Ports}}' | awk '$0 ~ /->/ {print $1}' | sort -u | tr '\n' ' ')
  [ "$published" = "caddy " ] && ok "published by: $published" || bad "published by: $published"
  local listeners
  listeners=$(ss -ltn | awk 'NR>1 {print $4}' | grep -E ":($HTTP_PORT|$HTTPS_PORT)\$" | sort | tr '\n' ' ')
  echo "  host listeners: $listeners"
  case "$listeners" in *"127.0.0.1:$HTTP_PORT"*"127.0.0.1:$HTTPS_PORT"*|*"127.0.0.1:$HTTPS_PORT"*"127.0.0.1:$HTTP_PORT"*) ok "bound to loopback only" ;; *) bad "unexpected listeners" ;; esac

  echo "== networks"
  for n in edge data; do
    local subnet
    subnet=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}}{{end}}' "${PROJECT}_$n")
    echo "  $n: $subnet internal=$(docker network inspect -f '{{.Internal}}' "${PROJECT}_$n")"
  done
  [ "$(docker network inspect -f '{{.Internal}}' "${PROJECT}_data")" = "true" ] && ok "data is internal" || bad "data is not internal"

  echo "== containers are hardened and non-root"
  for s in caddy frontend backend db fake-gateway; do
    local id
    id=$(compose ps -q "$s")
    local ro caps nnp user
    ro=$(docker inspect -f '{{.HostConfig.ReadonlyRootfs}}' "$id")
    caps=$(docker inspect -f '{{.HostConfig.CapDrop}}' "$id")
    nnp=$(docker inspect -f '{{.HostConfig.SecurityOpt}}' "$id")
    user=$(docker top "$id" -eo user,pid | sed -n 2p | awk '{print $1}')
    echo "  $s: readonly=$ro cap_drop=$caps $nnp process_user=$user"
    [ "$ro" = "true" ] && [[ "$caps" == *ALL* ]] && [[ "$nnp" == *no-new-privileges* ]] || bad "$s not hardened"
    [ "$user" != "root" ] && [ "$user" != "0" ] || bad "$s runs as root"
  done

  echo "== through Caddy"
  local base="https://localhost:$HTTPS_PORT$BASE_PATH"
  local code
  code=$(curl -sk -o /dev/null -w '%{http_code}' "$base/metrics"); [ "$code" = 404 ] && ok "/metrics -> 404" || bad "/metrics -> $code"
  code=$(curl -sk -o /dev/null -w '%{http_code}' "$base/metrics/x"); [ "$code" = 404 ] && ok "/metrics/x -> 404" || bad "/metrics/x -> $code"
  code=$(curl -sk -o /dev/null -w '%{http_code}' "$base/healthz"); [ "$code" = 200 ] && ok "/healthz -> 200" || bad "/healthz -> $code"
  code=$(curl -sk -o /dev/null -w '%{http_code}' "$base/readyz"); [ "$code" = 200 ] && ok "/readyz -> 200" || bad "/readyz -> $code"
  code=$(curl -sk -o /dev/null -w '%{http_code}' "$base/login"); [ "$code" = 200 ] && ok "/login -> 200" || bad "/login -> $code"
  code=$(curl -sk -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{}' "$base/webhooks/ocr"); [ "$code" = 404 ] && ok "/webhooks/ocr -> 404 (disabled)" || bad "/webhooks/ocr -> $code"
  code=$(curl -s -o /dev/null -w '%{http_code}' "http://localhost:$HTTP_PORT$BASE_PATH/login"); [ "$code" = 308 ] && ok "http -> https redirect (308)" || bad "http redirect -> $code"
  local headers
  headers=$(curl -skI "$base/login")
  grep -qi '^strict-transport-security:' <<<"$headers" && ok "HSTS" || bad "no HSTS"
  grep -qi "^content-security-policy:.*nonce-" <<<"$headers" && ok "CSP with nonce" || bad "no CSP"
  grep -qi '^x-content-type-options: nosniff' <<<"$headers" && ok "nosniff" || bad "no nosniff"
  ! grep -qiE '^(server|x-powered-by):' <<<"$headers" && ok "no Server / X-Powered-By" || { bad "server fingerprint"; grep -iE '^(server|x-powered-by):' <<<"$headers"; }
    ! grep -qi '^alt-svc:' <<<"$headers" && ok "no HTTP/3 advertisement (no UDP port published)" || bad "alt-svc advertised"
  echo "== unknown API route is a uniform 404"
  curl -sk "$base/api/web/nope" ; echo

  return $fail
}

# Runs the command blocks of docs/operations.md (first run, master-key rotation, backup)
# against the e2e stack, with `docker compose` pointed at it. They run from inside $E2E,
# so files they write (the backup dump) land there, never next to a real backup.
docs() {
  local doc=$ROOT/docs/operations.md
  (
  cd "$E2E"
  for block in first-run rotate-master-key backup; do
    echo "== docs/operations.md: $block"
    awk -v tag="$block" '$0 == "```sh " tag {on=1; next} on && $0 == "```" {on=0} on' "$doc" > "$E2E/$block.sh"
    [ -s "$E2E/$block.sh" ] || { echo "  FAIL  no '$block' block in $doc"; exit 1; }
    while IFS= read -r line <&3; do
      [ -n "$line" ] || continue
      echo "  \$ $line"
      case "$line" in
        "docker compose run --rm backend create-admin"*)
          # The documented command prompts on a terminal; give it a pseudo-terminal and type the password.
          local pw; pw=$(cat "$ADMIN_PASSWORD_FILE")
          printf '%s\n%s\n' "$pw" "$pw" | script -qec "docker compose --env-file $E2E/e2e.env --profile e2e ${line#docker compose }" /dev/null | tr -d '\r' | sed 's/^/    /'
          ;;
        docker\ compose\ *)
          local out rc=0
          out=$(eval "compose ${line#docker compose }" </dev/null 2>&1) || rc=$?
          grep -vE '^ (Container|Network|Volume|Image)|^\s*$' <<<"$out" | sed 's/^/    /' || true
          [ "$rc" = 0 ] || { echo "  FAIL  ($rc) $line"; exit 1; } ;;
        *) eval "$line" </dev/null ;;
      esac
    done 3< "$E2E/$block.sh"
  done
  # The documented backup command writes its dump to the working directory ($E2E).
  rm -f "$E2E"/ocr-*.dump
  ) || return 1
  echo "== the rotated master key still works"
  compose up -d --wait backend >/dev/null 2>&1 && echo "  ok    backend healthy after rotation"
}

down() {
  [ -f "$E2E/e2e.env" ] && compose down -v --remove-orphans || true
  rm -rf "$E2E"
}

case "${1:-all}" in
  up) up ;;
  verify) verify ;;
  test) scripts/e2e-test.sh "$HTTPS_PORT" "$ADMIN_USER" "$ADMIN_PASSWORD_FILE" "$OCR_SECRETS_DIR" "$BASE_PATH" ;;
  down) down ;;
  docs) docs ;;
  all) trap down EXIT; up; verify; docs; scripts/e2e-test.sh "$HTTPS_PORT" "$ADMIN_USER" "$ADMIN_PASSWORD_FILE" "$OCR_SECRETS_DIR" "$BASE_PATH" ;;
  *) echo "usage: $0 up|verify|docs|test|down" >&2; exit 2 ;;
esac
