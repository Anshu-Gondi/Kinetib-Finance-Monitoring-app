-- Kinetib Cloud Sync Phase 3: external identities and persistent device sessions.
-- Additive only. Existing users.id BIGINT and financial rows are untouched.
-- These tables are intended for the trusted Rust cloud backend, not Supabase
-- Data API clients. RLS remains enabled and ordinary API roles receive no grants.

CREATE TABLE IF NOT EXISTS public.user_identities (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('google')),
    provider_subject VARCHAR(255) NOT NULL CHECK (octet_length(provider_subject) BETWEEN 1 AND 255),
    email VARCHAR(255) NOT NULL CHECK (octet_length(email) BETWEEN 3 AND 255),
    email_verified BOOLEAN NOT NULL CHECK (email_verified = TRUE),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= created_at_unix),
    UNIQUE (provider, provider_subject),
    UNIQUE (user_id, provider)
);

CREATE INDEX IF NOT EXISTS idx_user_identities_user
    ON public.user_identities (user_id, provider);

CREATE TABLE IF NOT EXISTS public.cloud_devices (
    user_id BIGINT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    device_id UUID NOT NULL,
    device_class TEXT NOT NULL CHECK (
        device_class IN ('desktop', 'laptop', 'tablet', 'phone', 'watch', 'embedded', 'browser', 'unknown')
    ),
    display_name VARCHAR(128) NOT NULL CHECK (
        octet_length(display_name) BETWEEN 1 AND 128
    ),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    last_seen_at_unix BIGINT NOT NULL CHECK (last_seen_at_unix >= created_at_unix),
    revoked_at_unix BIGINT NULL CHECK (revoked_at_unix IS NULL OR revoked_at_unix >= last_seen_at_unix),
    PRIMARY KEY (user_id, device_id)
);

CREATE INDEX IF NOT EXISTS idx_cloud_devices_owner_active
    ON public.cloud_devices (user_id, last_seen_at_unix DESC)
    WHERE revoked_at_unix IS NULL;

CREATE TABLE IF NOT EXISTS public.cloud_sessions (
    session_id UUID PRIMARY KEY,
    user_id BIGINT NOT NULL,
    device_id UUID NOT NULL,
    provider public.auth_provider_enum NOT NULL,
    access_token_hash BYTEA NOT NULL UNIQUE CHECK (octet_length(access_token_hash) = 32),
    access_expires_at_unix BIGINT NOT NULL CHECK (access_expires_at_unix > 0),
    refresh_expires_at_unix BIGINT NOT NULL CHECK (refresh_expires_at_unix > access_expires_at_unix),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    last_rotated_at_unix BIGINT NOT NULL CHECK (last_rotated_at_unix >= created_at_unix),
    revoked_at_unix BIGINT NULL CHECK (revoked_at_unix IS NULL OR revoked_at_unix >= created_at_unix),
    FOREIGN KEY (user_id, device_id)
        REFERENCES public.cloud_devices (user_id, device_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_cloud_sessions_owner_device_active
    ON public.cloud_sessions (user_id, device_id, access_expires_at_unix DESC)
    WHERE revoked_at_unix IS NULL;

-- The local kernel has one stable installation identity. A new login on that
-- installation replaces its previous active session; separate devices retain
-- independent sessions. This also bounds orphan sessions after an ambiguous
-- refresh response.
CREATE UNIQUE INDEX IF NOT EXISTS idx_cloud_sessions_one_active_per_device
    ON public.cloud_sessions (user_id, device_id)
    WHERE revoked_at_unix IS NULL;

-- Every refresh-token hash is retained until session expiry so reuse of any
-- rotated token can revoke the entire session, not just the immediately prior
-- generation. Raw bearer/refresh tokens are never stored.
CREATE TABLE IF NOT EXISTS public.cloud_session_refresh_tokens (
    token_hash BYTEA PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    session_id UUID NOT NULL REFERENCES public.cloud_sessions(session_id) ON DELETE CASCADE,
    generation BIGINT NOT NULL CHECK (generation >= 0),
    issued_at_unix BIGINT NOT NULL CHECK (issued_at_unix >= 0),
    expires_at_unix BIGINT NOT NULL CHECK (expires_at_unix > issued_at_unix),
    used_at_unix BIGINT NULL CHECK (used_at_unix IS NULL OR used_at_unix >= issued_at_unix),
    UNIQUE (session_id, generation)
);

CREATE INDEX IF NOT EXISTS idx_cloud_refresh_tokens_session
    ON public.cloud_session_refresh_tokens (session_id, generation DESC);

ALTER TABLE public.user_identities ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.cloud_devices ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.cloud_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.cloud_session_refresh_tokens ENABLE ROW LEVEL SECURITY;

REVOKE ALL PRIVILEGES ON TABLE public.user_identities,
    public.cloud_devices,
    public.cloud_sessions,
    public.cloud_session_refresh_tokens
FROM PUBLIC, anon, authenticated, service_role;

DO $cloud_auth_sequences$
DECLARE
    sequence_name TEXT;
BEGIN
    sequence_name := pg_get_serial_sequence('public.user_identities', 'id');
    IF sequence_name IS NOT NULL THEN
        EXECUTE format(
            'REVOKE ALL PRIVILEGES ON SEQUENCE %s FROM PUBLIC, anon, authenticated, service_role',
            sequence_name::regclass
        );
    END IF;
END
$cloud_auth_sequences$;
