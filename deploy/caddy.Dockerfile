# syntax=docker/dockerfile:1
# Caddy with the per-IP rate-limit module (the stock image has none).
FROM caddy:2-builder AS builder
RUN xcaddy build --with github.com/mholt/caddy-ratelimit

FROM caddy:2
COPY --from=builder /usr/bin/caddy /usr/bin/caddy

# Run unprivileged. The state volumes are created from these directories, so they
# must belong to that user; ports 80/443 are bound through a sysctl in the compose
# file, not through a capability.
# The binary ships with a file capability (cap_net_bind_service); with every
# capability dropped the kernel refuses to run it, and the sysctl makes it moot.
RUN setcap -r /usr/bin/caddy \
    && mkdir -p /data/caddy /config/caddy \
    && chown -R 65532:65532 /data /config
USER 65532:65532
