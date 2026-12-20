-- The GitHub App created from the admin (manifest flow). At most one row.
CREATE TABLE github_app (
    id              INT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    app_id          BIGINT NOT NULL,
    slug            TEXT NOT NULL,
    name            TEXT NOT NULL,
    html_url        TEXT NOT NULL,
    owner_login     TEXT NOT NULL,
    client_id       TEXT NOT NULL,
    private_key_pem TEXT NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
