# Reproducible Rust dev/CI toolchain for hosts without a native Rust install.
# Built and used by scripts/cargo.sh (image tag: ocr-rust-dev:1.99.1-node).
FROM rust:1.99.1-bookworm

RUN rustup component add clippy rustfmt

# cargo-deny (pinned release + checksum)
ARG CARGO_DENY_VERSION=0.20.2
ARG CARGO_DENY_SHA256=9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f
RUN set -eux; \
    f="cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl"; \
    curl -fsSLo /tmp/deny.tgz "https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/${f}.tar.gz"; \
    echo "${CARGO_DENY_SHA256}  /tmp/deny.tgz" | sha256sum -c -; \
    tar -xzf /tmp/deny.tgz -C /tmp; \
    install -m 0755 "/tmp/${f}/cargo-deny" /usr/local/cargo/bin/cargo-deny; \
    rm -rf /tmp/deny.tgz "/tmp/${f}"

# sqlx-cli for migrations and offline query metadata
RUN cargo install sqlx-cli --version 0.8.6 --locked --no-default-features --features rustls,postgres \
    && rm -rf /usr/local/cargo/registry /usr/local/cargo/git

# Node.js: runs the Node example in docs/machine-api.md from the doc-example test
RUN apt-get update && apt-get install -y --no-install-recommends nodejs \
    && rm -rf /var/lib/apt/lists/*
