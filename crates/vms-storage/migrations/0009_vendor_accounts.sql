-- Linked vendor accounts (Hik-Connect, DMSS, EZVIZ, Imou Life) and their camera lists.
-- No secret is stored here: credential_ref names the OS password store entry of the vendor
-- session, and fingerprint is a SHA-256 of the vendor's stable account id, never the id.

CREATE TABLE vendor_accounts (
    id              TEXT PRIMARY KEY,
    provider        TEXT NOT NULL CHECK (provider IN ('hik_connect', 'dmss', 'ezviz', 'imou_life')),
    region          TEXT NOT NULL CHECK (length(region) BETWEEN 2 AND 16),
    fingerprint     TEXT NOT NULL CHECK (length(fingerprint) = 64),
    label           TEXT NOT NULL,
    site_id         TEXT NOT NULL REFERENCES sites(id) ON DELETE RESTRICT,
    status          TEXT NOT NULL CHECK (status IN ('active', 'needs_sign_in', 'access_revoked')),
    credential_ref  TEXT NOT NULL UNIQUE,
    linked_by       TEXT REFERENCES users(id) ON DELETE SET NULL,
    linked_at       TEXT NOT NULL,
    last_sync_at    TEXT,
    UNIQUE (provider, region, fingerprint)
);

-- One row per channel the account lists. Rows a complete sync no longer lists keep their
-- place with missing_since set; a failed sync changes nothing.
CREATE TABLE vendor_account_cameras (
    account_id      TEXT NOT NULL REFERENCES vendor_accounts(id) ON DELETE CASCADE,
    device_key      TEXT NOT NULL CHECK (length(device_key) BETWEEN 1 AND 128),
    channel_no      INTEGER NOT NULL CHECK (channel_no BETWEEN 1 AND 512),
    channel_key     TEXT NOT NULL,
    device_name     TEXT NOT NULL,
    name            TEXT NOT NULL,
    kind            TEXT NOT NULL,
    serial          TEXT,
    ownership       TEXT NOT NULL CHECK (ownership IN ('own', 'shared', 'unknown')),
    access          TEXT NOT NULL CHECK (access IN ('allowed', 'needs_permission')),
    online          INTEGER CHECK (online IN (0, 1)),
    route_vendor    TEXT,
    route_host      TEXT,
    first_seen_at   TEXT NOT NULL,
    last_seen_at    TEXT NOT NULL,
    missing_since   TEXT,
    channel_id      TEXT REFERENCES channels(id) ON DELETE SET NULL,
    CHECK ((route_vendor IS NULL) = (route_host IS NULL)),
    PRIMARY KEY (account_id, device_key, channel_no)
);
CREATE INDEX vendor_account_cameras_channel ON vendor_account_cameras(channel_id);
