# Developer entry points. Rust runs natively if installed, otherwise in the pinned
# dev image (see scripts/cargo.sh). Node tooling uses corepack-managed pnpm.
SHELL := /usr/bin/env bash
CARGO := scripts/cargo.sh
PNPM := cd frontend && corepack pnpm

.PHONY: check backend-check frontend-check fmt fmt-check clippy test deny openapi \
        dev-db-up dev-db-down sqlx-prepare fe-install fe-build scan-bundle e2e

## Full quality gate (CI): formatting, lint, tests, supply-chain checks.
check: backend-check frontend-check

backend-check: fmt-check clippy test deny

frontend-check:
	$(PNPM) lint
	$(PNPM) typecheck
	$(PNPM) test
	$(PNPM) audit --prod

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

clippy:
	SQLX_OFFLINE=true $(CARGO) clippy --workspace --all-targets -- -D warnings

## Backend tests need Postgres: they use $$DATABASE_URL (see `make dev-db-up`).
## When it is unset, a throwaway dev DB is started automatically.
test:
	@if [ -z "$${DATABASE_URL:-}" ]; then eval "$$(scripts/dev-db.sh up)"; fi; \
	  SQLX_OFFLINE=true $(CARGO) test --workspace

deny:
	$(CARGO) deny check

## Regenerate docs/openapi.json from the machine API handlers (tests fail when it is stale).
openapi:
	@SQLX_OFFLINE=true $(CARGO) run -q -- openapi > docs/openapi.json.tmp && mv docs/openapi.json.tmp docs/openapi.json

dev-db-up:
	@scripts/dev-db.sh up

dev-db-down:
	@scripts/dev-db.sh down

## Regenerate backend/.sqlx offline query metadata against a migrated dev DB.
sqlx-prepare:
	@eval "$$(scripts/dev-db.sh up)"; \
	  $(CARGO) sqlx database reset -y --source migrations && \
	  $(CARGO) sqlx prepare --workspace -- --all-targets

fe-install:
	$(PNPM) install --frozen-lockfile

fe-build:
	$(PNPM) build

## Scan the production frontend build for leaked secrets / gateway identifiers.
scan-bundle: fe-build
	scripts/scan-bundle-for-secrets.sh frontend/.next

## End-to-end smoke suite against the compose "e2e" profile.
e2e:
	scripts/e2e.sh
