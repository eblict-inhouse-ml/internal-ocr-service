#!/usr/bin/env bash
# Creates the edge network once, with the pinned subnet from .env.example, for use behind
# the shared gateway nginx (docker-compose.gateway.yml). Safe to re-run.
#
# NEVER create a Docker network without a subnet on this host: the default pool is
# 172.18.0.0/16, which takes the route back to the SSH clients and disconnects them.
set -euo pipefail

NAME=ocr-service_edge
SUBNET=${OCR_EDGE_SUBNET:-172.20.151.0/27}

if existing=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}}{{end}}' "$NAME" 2>/dev/null); then
  [ "$existing" = "$SUBNET" ] && { echo "$NAME already exists ($existing)"; exit 0; }
  echo "$NAME exists with subnet $existing, expected $SUBNET" >&2
  exit 1
fi
if ip -4 route | awk '{print $1}' | grep -qx "$SUBNET"; then
  echo "$SUBNET is already routed on this host; pick another with OCR_EDGE_SUBNET" >&2
  exit 1
fi
docker network create --driver bridge --subnet "$SUBNET" "$NAME" >/dev/null
echo "created $NAME ($SUBNET)"
