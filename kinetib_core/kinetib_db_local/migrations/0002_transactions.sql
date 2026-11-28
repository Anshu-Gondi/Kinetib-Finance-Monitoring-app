-- LocalOnly transaction rows live in the same SQLite database as their local
-- identity. They are never mirrored to PostgreSQL without explicit CloudSync.
CREATE TABLE IF NOT EXISTS transactions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES local_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 128),
    price REAL NOT NULL CHECK (
        price BETWEEN -1.7976931348623157e308 AND 1.7976931348623157e308
    ),
    description TEXT NOT NULL CHECK (length(CAST(description AS BLOB)) <= 512),
    datetime INTEGER NOT NULL,
    category TEXT NOT NULL CHECK (length(CAST(category AS BLOB)) BETWEEN 1 AND 64),
    is_recurring INTEGER NOT NULL CHECK (is_recurring IN (0, 1)),
    recurring_frequency TEXT NULL CHECK (
        recurring_frequency IS NULL OR recurring_frequency IN ('daily', 'weekly', 'monthly')
    ),
    receipt_url TEXT NULL CHECK (
        receipt_url IS NULL OR length(CAST(receipt_url AS BLOB)) <= 512
    ),
    CHECK (
        (is_recurring = 1 AND recurring_frequency IS NOT NULL)
        OR (is_recurring = 0 AND recurring_frequency IS NULL)
    )
);

CREATE INDEX IF NOT EXISTS idx_transactions_user_datetime_id
    ON transactions (user_id, datetime DESC, id DESC);
