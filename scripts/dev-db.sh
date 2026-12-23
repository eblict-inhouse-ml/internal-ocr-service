#!/usr/bin/env bash
# Throwaway Postgres for development and tests. Not published on any host port;
# reachable only on the Docker network "ocr-dev-net" (used by scripts/cargo.sh).
#
#   scripts/dev-db.sh up     # start (idempotent) and print the DATABASE_URL to export
#   scripts/dev-db.sh url    # print the DATABASE_URL
#   scripts/dev-db.sh down   # stop and remove container + network
#
# The network gets a pinned /27 from this host's 172.20.X.0/27 plan. Never let
# Docker pick one: its default pool hands out 172.18.0.0/16, which takes the
# route back to the SSH clients and drops every SSH session on the host.
# Override with OCR_DEV_SUBNET only for a range that is free on your machine.
set -euo pipefail

NET=ocr-dev-net
SUBNET=${OCR_DEV_SUBNET:-172.20.150.0/27}
NAME=ocr-dev-db
IMAGE=postgres:16-alpine
CACHE=${XDG_CACHE_HOME:-$HOME/.cache}/internal-ocr-service
PWFILE="$CACHE/dev-db-password"

mkdir -p "$CACHE"
if [ ! -s "$PWFILE" ]; then
  (umask 077; head -c 18 /dev/urandom | base64 | tr -d '/+=' > "$PWFILE")
fi
PW=$(cat "$PWFILE")
url() { echo "postgres://postgres:${PW}@${NAME}:5432/ocr_dev"; }

case "${1:-up}" in
  up)
    # A network left over from before the subnet was pinned (or created with a
    # different OCR_DEV_SUBNET) is recreated; the DB is throwaway (tmpfs).
    current=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}}{{end}}' "$NET" 2>/dev/null || true)
    if [ -n "$current" ] && [ "$current" != "$SUBNET" ]; then
      echo "dev-db: $NET has subnet $current, expected $SUBNET; recreating" >&2
      docker rm -f "$NAME" >/dev/null 2>&1 || true
      docker network rm "$NET" >/dev/null
      current=
    fi
    if [ -z "$current" ]; then
      docker network create --driver bridge --subnet "$SUBNET" "$NET" >/dev/null
    fi
    if ! docker container inspect "$NAME" >/dev/null 2>&1; then
      docker run -d --name "$NAME" --network "$NET" \
        -e POSTGRES_PASSWORD="$PW" -e POSTGRES_DB=ocr_dev \
        --tmpfs /var/lib/postgresql/data \
        "$IMAGE" -c fsync=off -c max_connections=300 >/dev/null
    fi
    for _ in $(seq 1 60); do
      docker exec "$NAME" pg_isready -U postgres -d ocr_dev >/dev/null 2>&1 && break
      sleep 1
    done
    echo "export OCR_DEV_NETWORK=$NET DATABASE_URL=$(url)"
    ;;
  url) url ;;
  down)
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    ;;
  *) echo "usage: $0 up|url|down" >&2; exit 2 ;;
esac
