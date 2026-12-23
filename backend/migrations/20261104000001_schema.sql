-- Core schema (design D13). Documents and OCR results are never stored here:
-- only metadata, status history, credentials (hashed or encrypted), and audit.

CREATE EXTENSION IF NOT EXISTS citext;

CREATE TABLE users (
    id                  uuid        PRIMARY KEY,
    username            citext      NOT NULL UNIQUE
                                    CHECK (char_length(username) BETWEEN 1 AND 64),
    password_hash       text        NOT NULL CHECK (password_hash LIKE '$argon2id$%'),
    role                text        NOT NULL CHECK (role IN ('admin', 'user')),
    is_active           boolean     NOT NULL DEFAULT true,
    failed_logins       integer     NOT NULL DEFAULT 0 CHECK (failed_logins >= 0),
    locked_until        timestamptz,
    password_changed_at timestamptz NOT NULL DEFAULT now(),
    created_at          timestamptz NOT NULL DEFAULT now(),
    updated_at          timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE sessions (
    id           uuid        PRIMARY KEY,
    -- SHA-256 of the cookie token; the token itself is never stored.
    token_hash   bytea       NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    user_id      uuid        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    csrf_token   text        NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL,
    ip           inet,
    user_agent   text        CHECK (char_length(user_agent) <= 256)
);
CREATE INDEX sessions_user_id_idx ON sessions (user_id);
CREATE INDEX sessions_expires_at_idx ON sessions (expires_at);

CREATE TABLE machine_clients (
    id                 uuid        PRIMARY KEY,
    client_id          text        NOT NULL UNIQUE CHECK (client_id ~ '^oc_[A-Za-z0-9]{16}$'),
    name               text        NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    is_active          boolean     NOT NULL DEFAULT true,
    ip_allowlist       cidr[]      NOT NULL DEFAULT '{}',
    rate_limit_per_min integer     NOT NULL CHECK (rate_limit_per_min > 0),
    created_by         uuid        REFERENCES users (id) ON DELETE SET NULL,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    revoked_at         timestamptz
);

-- AES-256-GCM ciphertext of each client secret under APP_MASTER_KEY.
CREATE TABLE machine_client_secrets (
    id          uuid        PRIMARY KEY,
    client_fk   uuid        NOT NULL REFERENCES machine_clients (id) ON DELETE CASCADE,
    ciphertext  bytea       NOT NULL,
    nonce       bytea       NOT NULL CHECK (octet_length(nonce) = 12),
    key_version integer     NOT NULL CHECK (key_version >= 1),
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- NULL: the current secret. Set on rotation to the end of the grace period.
    valid_until timestamptz,
    revoked_at  timestamptz
);
CREATE INDEX machine_client_secrets_client_idx ON machine_client_secrets (client_fk);
CREATE UNIQUE INDEX machine_client_secrets_one_current_idx
    ON machine_client_secrets (client_fk)
    WHERE valid_until IS NULL AND revoked_at IS NULL;

CREATE TABLE client_nonces (
    client_fk  uuid        NOT NULL REFERENCES machine_clients (id) ON DELETE CASCADE,
    nonce      text        NOT NULL CHECK (nonce ~ '^[A-Za-z0-9_-]{16,64}$'),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (client_fk, nonce)
);
CREATE INDEX client_nonces_expires_at_idx ON client_nonces (expires_at);

CREATE TABLE jobs (
    id                  uuid        PRIMARY KEY,
    owner_user_id       uuid        REFERENCES users (id) ON DELETE RESTRICT,
    owner_client_id     uuid        REFERENCES machine_clients (id) ON DELETE RESTRICT,
    filename            text        NOT NULL CHECK (char_length(filename) BETWEEN 1 AND 200),
    media_type          text        NOT NULL CHECK (media_type IN (
                                        'application/pdf', 'image/png', 'image/jpeg', 'image/tiff')),
    size_bytes          bigint      NOT NULL CHECK (size_bytes >= 0),
    page_count          integer     NOT NULL CHECK (page_count >= 1),
    status              text        NOT NULL CHECK (status IN (
                                        'submitting', 'processing', 'queued', 'completed', 'failed')),
    upstream_trace_id   text        UNIQUE,
    upstream_project_id text,
    upstream_status     text,
    progress            jsonb,
    error_code          text,
    error_message       text,
    last_event_at       timestamptz,
    lease_owner         text,
    lease_expires_at    timestamptz,
    created_at          timestamptz NOT NULL DEFAULT now(),
    updated_at          timestamptz NOT NULL DEFAULT now(),
    finished_at         timestamptz,
    CONSTRAINT jobs_exactly_one_owner CHECK (num_nonnulls(owner_user_id, owner_client_id) = 1),
    CONSTRAINT jobs_terminal_has_finished_at CHECK (
        (status IN ('completed', 'failed')) = (finished_at IS NOT NULL))
);
CREATE INDEX jobs_owner_user_idx ON jobs (owner_user_id, created_at DESC, id DESC)
    WHERE owner_user_id IS NOT NULL;
CREATE INDEX jobs_owner_client_idx ON jobs (owner_client_id, created_at DESC, id DESC)
    WHERE owner_client_id IS NOT NULL;
CREATE INDEX jobs_active_idx ON jobs (status) WHERE status IN ('processing', 'queued');
CREATE INDEX jobs_created_at_idx ON jobs (created_at DESC, id DESC);

CREATE TABLE job_events (
    id              bigserial   PRIMARY KEY,
    job_id          uuid        NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    source          text        NOT NULL CHECK (source IN ('sse', 'progress', 'webhook', 'system')),
    upstream_status text,
    status          text        NOT NULL CHECK (status IN (
                                    'submitting', 'processing', 'queued', 'completed', 'failed')),
    progress        jsonb,
    occurred_at     timestamptz NOT NULL,
    recorded_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX job_events_job_idx ON job_events (job_id, id);

CREATE TABLE webhook_events (
    event_id     text        PRIMARY KEY CHECK (char_length(event_id) BETWEEN 1 AND 200),
    type         text,
    occurred_at  timestamptz,
    payload      jsonb       NOT NULL,
    received_at  timestamptz NOT NULL DEFAULT now(),
    processed_at timestamptz,
    outcome      text        CHECK (outcome IN ('applied', 'ignored', 'unmatched', 'invalid'))
);
CREATE INDEX webhook_events_unprocessed_idx ON webhook_events (received_at)
    WHERE processed_at IS NULL;

-- Append-only: the runtime role may only INSERT and SELECT (next migration).
-- No foreign keys, so job retention never removes audit rows.
CREATE TABLE audit_log (
    id          bigserial   PRIMARY KEY,
    at          timestamptz NOT NULL DEFAULT now(),
    actor_kind  text        NOT NULL CHECK (actor_kind IN ('user', 'client', 'system', 'anonymous')),
    actor_id    text,
    action      text        NOT NULL,
    target_kind text,
    target_id   text,
    source_ip   inet,
    outcome     text        NOT NULL CHECK (outcome IN ('success', 'failure')),
    details     jsonb       NOT NULL DEFAULT '{}'::jsonb
);
CREATE INDEX audit_log_at_idx ON audit_log (at DESC, id DESC);
CREATE INDEX audit_log_action_at_idx ON audit_log (action, at DESC);
CREATE INDEX audit_log_actor_at_idx ON audit_log (actor_id, at DESC);
