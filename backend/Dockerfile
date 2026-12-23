# syntax=docker/dockerfile:1
# Backend image. Build context: backend/.
#
#   docker build -t ocr-backend backend                       # the service (default target)
#   docker build -t ocr-fake-gateway --target fake-gateway backend   # e2e only
#
# The one image serves every command: `ocr-backend` (serve), `migrate`,
# `create-admin`, `check-gateway`, `healthcheck`.

FROM rust:1.99.1-bookworm AS build
# The toolchain is already the pinned one; skip rust-toolchain.toml's component installs.
ENV RUSTUP_TOOLCHAIN=1.99.1 SQLX_OFFLINE=true CARGO_TERM_COLOR=never
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY fake-gateway ./fake-gateway
COPY migrations ./migrations
COPY .sqlx ./.sqlx
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p ocr-backend -p fake-gateway \
    && mkdir -p /out \
    && cp target/release/ocr-backend target/release/fake-gateway /out/

# Fake OCR gateway for the compose "e2e" profile. Never deployed to production.
FROM gcr.io/distroless/cc-debian12:nonroot AS fake-gateway
COPY --from=build /out/fake-gateway /usr/local/bin/fake-gateway
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/fake-gateway"]

# The service. distroless has no shell, package manager, or root user.
FROM gcr.io/distroless/cc-debian12:nonroot AS backend
COPY --from=build /out/ocr-backend /usr/local/bin/ocr-backend
USER nonroot:nonroot
EXPOSE 8080 9090
ENTRYPOINT ["/usr/local/bin/ocr-backend"]
