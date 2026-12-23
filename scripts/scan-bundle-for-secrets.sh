#!/usr/bin/env bash
# Fail if a built frontend bundle contains any backend secret or gateway identifier.
#
#   scripts/scan-bundle-for-secrets.sh [build-dir] [env-file]
#
# build-dir defaults to frontend/.next. Secret values are taken from the current
# environment (NAME or NAME_FILE) and, optionally, from an env file. Values are only
# held in memory and are NEVER printed: on a hit, only the variable name and the
# offending file paths are reported.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DIR=${1:-$ROOT/frontend/.next}
ENV_FILE=${2:-}
NAMES=(OCR_GATEWAY_API_KEY OCR_GATEWAY_API_SECRET APP_MASTER_KEY DATABASE_PASSWORD POSTGRES_PASSWORD)

[ -d "$DIR" ] || { echo "build dir not found: $DIR" >&2; exit 2; }

declare -A VALUES=()
for n in "${NAMES[@]}"; do
  v=${!n:-}
  f_var="${n}_FILE"
  if [ -z "$v" ] && [ -n "${!f_var:-}" ] && [ -r "${!f_var}" ]; then
    v=$(<"${!f_var}")
  fi
  if [ -z "$v" ] && [ -n "$ENV_FILE" ] && [ -r "$ENV_FILE" ]; then
    v=$(grep -E "^${n}=" "$ENV_FILE" | tail -1 | cut -d= -f2- || true)
  fi
  v=${v%$'\n'}
  # Skip empty/placeholder/very short values to avoid meaningless matches.
  if [ -n "$v" ] && [ "$v" != "CHANGE_ME" ] && [ ${#v} -ge 8 ]; then
    VALUES[$n]=$v
  fi
done

fail=0
for n in "${!VALUES[@]}"; do
  hits=$(grep -rlF -e "${VALUES[$n]}" "$DIR" 2>/dev/null || true)
  if [ -n "$hits" ]; then
    echo "LEAK: value of $n found in:" >&2
    echo "$hits" | sed 's/^/  /' >&2
    fail=1
  fi
done

ident_hits=$(grep -rlE 'OCR_GATEWAY_[A-Z_]+' "$DIR" 2>/dev/null | grep -v '/cache/' || true)
if [ -n "$ident_hits" ]; then
  echo "LEAK: OCR_GATEWAY_* identifier found in:" >&2
  echo "$ident_hits" | sed 's/^/  /' >&2
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "bundle scan OK (${#VALUES[@]} secret value(s) checked) in $DIR"
