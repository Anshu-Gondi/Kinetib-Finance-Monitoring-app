-- Stable installation identity used by the local kernel to bind cloud devices.
-- Existing local users and financial rows are preserved.
ALTER TABLE local_users
    ADD COLUMN display_name TEXT NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS local_installation_identity (
    singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
    device_id TEXT NOT NULL UNIQUE CHECK (length(device_id) = 36),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0)
);
