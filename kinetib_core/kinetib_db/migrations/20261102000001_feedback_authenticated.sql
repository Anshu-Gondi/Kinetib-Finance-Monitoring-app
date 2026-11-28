-- Authenticated feedback cutover.
-- Historical rows from the first guest-capable draft remain unassigned (NULL
-- user_id); they are never attributed to an arbitrary account. The NOT VALID
-- check is still enforced for new INSERT/UPDATE rows.

ALTER TABLE feedback_submissions
    ADD COLUMN IF NOT EXISTS user_id BIGINT NULL REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE feedback_submissions
    ADD COLUMN IF NOT EXISTS affected_feature TEXT NULL;

ALTER TABLE feedback_submissions
    ADD COLUMN IF NOT EXISTS contact_name TEXT NULL;

ALTER TABLE feedback_submissions
    DROP CONSTRAINT IF EXISTS feedback_submissions_submission_id_key;

ALTER TABLE feedback_submissions
    ADD CONSTRAINT feedback_submissions_authenticated_user_required
    CHECK (user_id IS NOT NULL) NOT VALID;

ALTER TABLE feedback_submissions
    ADD CONSTRAINT feedback_submissions_affected_feature_valid
    CHECK (
        affected_feature IS NULL OR affected_feature IN (
            'dashboard', 'transactions', 'budgets', 'emi', 'analytics',
            'chat', 'vision', 'voice', 'authentication', 'settings',
            'feedback', 'other'
        )
    );

ALTER TABLE feedback_submissions
    ADD CONSTRAINT feedback_submissions_contact_name_length
    CHECK (contact_name IS NULL OR octet_length(contact_name) BETWEEN 1 AND 120);

ALTER TABLE feedback_submissions
    ADD CONSTRAINT feedback_submissions_contact_name_consent
    CHECK (contact_consent = TRUE OR contact_name IS NULL);

CREATE UNIQUE INDEX IF NOT EXISTS idx_feedback_submissions_owner_submission
    ON feedback_submissions (user_id, submission_id);

CREATE INDEX IF NOT EXISTS idx_feedback_submissions_owner_created
    ON feedback_submissions (user_id, created_at DESC, id DESC)
    WHERE user_id IS NOT NULL;
