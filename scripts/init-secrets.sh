#!/usr/bin/env bash
# Creates the secret files docker compose mounts from ./secrets (or $OCR_SECRETS_DIR).
#
#   scripts/init-secrets.sh              generate the random secrets; you supply the gateway ones
#   scripts/init-secrets.sh --dummy-gateway   also write placeholder gateway values (e2e only)
#
# Existing files are never overwritten. Nothing is printed except file names.
#
# Random (generated here, locally):  postgres_password, database_password, app_master_key
# Yours (issued by the OCR gateway): ocr_gateway_api_key, ocr_gateway_api_secret
#   Write them yourself, without echoing or sharing them, e.g.
#     read -rs -p 'API key: ' v; printf '%s' "$v" > secrets/ocr_gateway_api_key; unset v
# Optional: ocr_gateway_basic_auth, created empty (= off). Only if a proxy in front
#   of the gateway asks for HTTP Basic auth (a 401 with `WWW-Authenticate: Basic`),
#   put `username:password` in it the same way:
#     read -rs -p 'user:password: ' v; printf '%s' "$v" > secrets/ocr_gateway_basic_auth; unset v
#
# File modes: the directory is 0700 (only you can enter it); files are 0644 so the
# non-root user inside each container can read its bind-mounted copy.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DIR=${OCR_SECRETS_DIR:-$ROOT/secrets}
DUMMY_GATEWAY=false
[ "${1:-}" = "--dummy-gateway" ] && DUMMY_GATEWAY=true

umask 077
mkdir -p "$DIR"
chmod 700 "$DIR"

write() {  # write NAME VALUE
  local file="$DIR/$1"
  if [ -s "$file" ]; then
    echo "kept     $1"
  else
    printf '%s' "$2" > "$file"
    chmod 644 "$file"
    echo "created  $1"
  fi
}

write postgres_password "$(openssl rand -base64 24 | tr -d '/+=\n')"
write database_password "$(openssl rand -base64 24 | tr -d '/+=\n')"
write app_master_key "$(openssl rand -base64 32 | tr -d '\n')"

# Optional, so an empty file is a valid state and is never replaced.
if [ -e "$DIR/ocr_gateway_basic_auth" ]; then
  echo "kept     ocr_gateway_basic_auth"
else
  : > "$DIR/ocr_gateway_basic_auth"
  chmod 644 "$DIR/ocr_gateway_basic_auth"
  echo "created  ocr_gateway_basic_auth  (empty: Basic auth off)"
fi

if $DUMMY_GATEWAY; then
  write ocr_gateway_api_key "e2e-gateway-key"
  write ocr_gateway_api_secret "e2e-gateway-secret"
else
  for n in ocr_gateway_api_key ocr_gateway_api_secret; do
    if [ -s "$DIR/$n" ]; then
      echo "kept     $n"
    else
      echo "MISSING  $n  <- write the value issued by the OCR gateway (see the header of this script)"
    fi
  done
fi
