-- Cloud feedback submissions.
-- This is additive: the legacy `feedbacks` table is intentionally untouched.
-- No client-supplied user ID is stored. The first version is guest-capable and
-- stores a contact address only when the user explicitly consents to contact.

CREATE TABLE feedback_submissions (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    submission_id UUID NOT NULL UNIQUE,
    request_hash TEXT NOT NULL CHECK (length(request_hash) = 64),
    category TEXT NOT NULL CHECK (
        category IN ('bug_report', 'feature_request', 'general', 'support')
    ),
    title TEXT NULL CHECK (
        title IS NULL OR length(title) <= 120
    ),
    message TEXT NOT NULL CHECK (
        length(btrim(message)) > 0
        AND length(message) <= 5000
        AND octet_length(message) <= 6000
    ),
    experience_rating SMALLINT NULL CHECK (
        experience_rating IS NULL OR experience_rating BETWEEN 1 AND 5
    ),
    contact_email TEXT NULL CHECK (
        contact_email IS NULL OR length(contact_email) <= 254
    ),
    contact_consent BOOLEAN NOT NULL DEFAULT FALSE,
    platform TEXT NOT NULL CHECK (
        platform IN ('linux', 'windows', 'macos', 'ios', 'android', 'web', 'embedded', 'other')
    ),
    app_version TEXT NOT NULL CHECK (
        length(btrim(app_version)) BETWEEN 1 AND 64
    ),
    diagnostics_consent BOOLEAN NOT NULL DEFAULT FALSE,
    diagnostics_json JSONB NULL CHECK (
        diagnostics_json IS NULL OR jsonb_typeof(diagnostics_json) = 'object'
    ),
    status TEXT NOT NULL DEFAULT 'new' CHECK (
        status IN ('new', 'triaged', 'in_progress', 'resolved', 'closed')
    ),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (
        (contact_consent = FALSE AND contact_email IS NULL)
        OR
        (contact_consent = TRUE AND contact_email IS NOT NULL)
    ),
    CHECK (
        diagnostics_json IS NULL OR diagnostics_consent = TRUE
    )
);

CREATE INDEX idx_feedback_submissions_status_created
    ON feedback_submissions (status, created_at DESC, id DESC);

CREATE INDEX idx_feedback_submissions_category_created
    ON feedback_submissions (category, created_at DESC, id DESC);

-- Prevent direct access through ordinary Supabase client roles.
-- The trusted backend connection currently uses a BYPASSRLS role.
ALTER TABLE public.feedback_submissions
    ENABLE ROW LEVEL SECURITY;
