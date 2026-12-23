#!/usr/bin/env bash
# Run cargo (or a cargo subcommand like `cargo sqlx`) for the backend workspace.
# Uses a native toolchain when present; otherwise runs inside the pinned dev image
# built from backend/dev.Dockerfile. Set OCR_FORCE_DOCKER=1 to always use Docker.
#
# Environment passed through: DATABASE_URL, SQLX_OFFLINE, RUST_LOG, RUST_BACKTRACE,
# OCR_TEST_* (test knobs). Set OCR_DEV_NETWORK to attach to a Docker network
# (scripts/dev-db.sh uses "ocr-dev-net").
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

if command -v cargo >/dev/null 2>&1 && [ -z "${OCR_FORCE_DOCKER:-}" ]; then
  cd "$ROOT/backend"
  exec cargo "$@"
fi

IMAGE=${RUST_DEV_IMAGE:-ocr-rust-dev:1.99.1-node}
if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  echo "Building dev toolchain image $IMAGE (one-time)..." >&2
  docker build -q -t "$IMAGE" -f "$ROOT/backend/dev.Dockerfile" "$ROOT/backend" >&2
fi

CACHE=${XDG_CACHE_HOME:-$HOME/.cache}/internal-ocr-service
mkdir -p "$CACHE/cargo"

args=(--rm -i -u "$(id -u):$(id -g)"
  -e HOME=/tmp -e CARGO_HOME=/cargo
  -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
  -e CARGO_TARGET_DIR=/work/backend/target
  -v "$CACHE/cargo:/cargo" -v "$ROOT:/work" -w /work/backend)
[ -t 0 ] && args+=(-t)
[ -n "${OCR_DEV_NETWORK:-}" ] && args+=(--network "$OCR_DEV_NETWORK")
for v in DATABASE_URL SQLX_OFFLINE RUST_LOG RUST_BACKTRACE RUST_TEST_THREADS; do
  [ -n "${!v:-}" ] && args+=(-e "$v")
done
while IFS='=' read -r name _; do
  args+=(-e "$name")
done < <(env | grep -E '^OCR_TEST_[A-Z0-9_]+=' || true)

exec docker run "${args[@]}" "$IMAGE" cargo "$@"
