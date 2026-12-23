-- Least-privilege runtime role (design D13). This migration runs as the owner
-- role (`ocr_migrator`); the service runs as `ocr_app`. The password of
-- `ocr_app` is set by `ocr-backend migrate` from DATABASE_PASSWORD, never here.

-- Roles are cluster-wide, and several databases may run this concurrently
-- (tests), so creation tolerates a role that already exists.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ocr_app') THEN
        BEGIN
            CREATE ROLE ocr_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE
                NOINHERIT NOREPLICATION NOBYPASSRLS;
        EXCEPTION WHEN duplicate_object OR unique_violation THEN
            NULL;
        END;
    END IF;
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO ocr_app', current_database());
END
$$;

GRANT USAGE ON SCHEMA public TO ocr_app;

GRANT SELECT, INSERT, UPDATE, DELETE ON
    users, sessions, machine_clients, machine_client_secrets, client_nonces,
    jobs, job_events, webhook_events
TO ocr_app;
GRANT USAGE ON SEQUENCE job_events_id_seq TO ocr_app;

-- Audit log: append and read only. No UPDATE, DELETE, or TRUNCATE.
GRANT SELECT, INSERT ON audit_log TO ocr_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO ocr_app;

-- Lets the service refuse to start while migrations are pending.
GRANT SELECT ON _sqlx_migrations TO ocr_app;

-- The only way for the runtime role to delete audit rows: retention purging of
-- rows older than the cutoff. The cutoff must be at least one day in the past,
-- so a compromised service cannot erase recent history.
CREATE FUNCTION purge_audit_before(cutoff timestamptz) RETURNS bigint
    LANGUAGE plpgsql
    SECURITY DEFINER
    SET search_path = pg_catalog, pg_temp
AS $$
DECLARE
    removed bigint;
BEGIN
    IF cutoff IS NULL OR cutoff > now() - interval '1 day' THEN
        RAISE EXCEPTION 'purge_audit_before: cutoff must be at least one day in the past'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    DELETE FROM public.audit_log WHERE at < cutoff;
    GET DIAGNOSTICS removed = ROW_COUNT;
    RETURN removed;
END
$$;

REVOKE ALL ON FUNCTION purge_audit_before(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION purge_audit_before(timestamptz) TO ocr_app;
