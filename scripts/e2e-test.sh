#!/usr/bin/env bash
# Runs the Playwright smoke suite (frontend/e2e) against the running e2e stack, inside
# the pinned Playwright image on the host network (so no Docker network is created).
# Called by scripts/e2e.sh; arguments: HTTPS_PORT ADMIN_USER ADMIN_PASSWORD_FILE SECRETS_DIR
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# The e2e stack's own compose project, never the real one (see scripts/e2e.sh).
export COMPOSE_PROJECT_NAME=${OCR_E2E_PROJECT:-ocr-e2e} COMPOSE_FILE=$ROOT/docker-compose.yml
unset COMPOSE_PROFILES
PORT=${1:?https port}; ADMIN_USER=${2:?admin user}; PASSWORD_FILE=${3:?password file}; BASE_PATH=${5-}
E2E=$(dirname "$PASSWORD_FILE")
VERSION=$(sed -n 's/.*"@playwright\/test": "\([0-9.]*\)".*/\1/p' "$ROOT/frontend/package.json")
IMAGE=mcr.microsoft.com/playwright:v${VERSION}-noble

# Trust anchor of Caddy's internal CA, for the Python example's TLS verification.
docker compose --env-file "$E2E/e2e.env" --profile e2e exec -T caddy \
  cat /data/caddy/pki/authorities/local/root.crt > "$E2E/root.crt"

rm -rf "$ROOT/frontend/test-results"
set +e
docker run --rm --network host --ipc=host \
  -e E2E_BASE_URL="https://localhost:$PORT$BASE_PATH/" -e E2E_ADMIN_USER="$ADMIN_USER" \
  -e E2E_OUTPUT_DIR=/tmp/pw-results \
  -v "$ROOT/frontend:/work/frontend" \
  -v "$ROOT/backend/tests/fixtures:/fixtures:ro" \
  -v "$ROOT/docs:/docs:ro" \
  -v "$PASSWORD_FILE:/run/admin_password:ro" \
  -v "$E2E/root.crt:/ca/root.crt:ro" \
  -w /work/frontend "$IMAGE" \
  bash -c 'npx playwright test; rc=$?; chown -R '"$(id -u):$(id -g)"' /work/frontend 2>/dev/null; exit $rc'
rc=$?
set -e
exit $rc
