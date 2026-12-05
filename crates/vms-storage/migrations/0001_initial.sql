-- Unified VMS schema v1. All timestamps are UTC RFC 3339 strings.
-- Passwords are never stored here: devices only carry an opaque credential_ref
-- that resolves through the OS secret store (PRD §4.8).

CREATE TABLE sites (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    timezone    TEXT NOT NULL,
    sort_order  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE areas (
    id          TEXT PRIMARY KEY,
    site_id     TEXT NOT NULL REFERENCES sites(id) ON DELETE CASCADE,
    parent_id   TEXT REFERENCES areas(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    sort_order  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE devices (
    id              TEXT PRIMARY KEY,
    site_id         TEXT NOT NULL REFERENCES sites(id) ON DELETE RESTRICT,
    name            TEXT NOT NULL,
    vendor          TEXT NOT NULL,
    kind            TEXT NOT NULL,
    host            TEXT NOT NULL,
    http_port       INTEGER NOT NULL,
    rtsp_port       INTEGER NOT NULL,
    https           INTEGER NOT NULL DEFAULT 0,
    model           TEXT,
    firmware        TEXT,
    serial          TEXT,
    credential_ref  TEXT,
    timezone        TEXT,
    clock_offset_ms INTEGER,
    last_probed_at  TEXT,
    UNIQUE (host, http_port)
);

CREATE TABLE channels (
    id                  TEXT PRIMARY KEY,
    device_id           TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    channel_index       INTEGER NOT NULL CHECK (channel_index >= 1),
    name                TEXT NOT NULL,
    area_id             TEXT REFERENCES areas(id) ON DELETE SET NULL,
    sort_order          INTEGER NOT NULL DEFAULT 0,
    enabled             INTEGER NOT NULL DEFAULT 1,
    live_path_override  TEXT,
    sub_path_override   TEXT,
    UNIQUE (device_id, channel_index)
);
CREATE INDEX channels_name ON channels(name);

CREATE TABLE capabilities (
    device_id       TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL,
    channel_index   INTEGER NOT NULL DEFAULT 0, -- 0 = device-wide
    status          TEXT NOT NULL,
    evidence        TEXT NOT NULL,
    firmware        TEXT,
    probed_at       TEXT NOT NULL,
    PRIMARY KEY (device_id, kind, channel_index)
);

CREATE TABLE camera_groups (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    site_id     TEXT REFERENCES sites(id) ON DELETE CASCADE
);

CREATE TABLE group_members (
    group_id    TEXT NOT NULL REFERENCES camera_groups(id) ON DELETE CASCADE,
    channel_id  TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    PRIMARY KEY (group_id, channel_id)
);

CREATE TABLE layouts (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    site_id     TEXT REFERENCES sites(id) ON DELETE CASCADE,
    grid_cells  INTEGER NOT NULL CHECK (grid_cells IN (1, 4, 9)),
    updated_at  TEXT NOT NULL
);

CREATE TABLE layout_slots (
    layout_id   TEXT NOT NULL REFERENCES layouts(id) ON DELETE CASCADE,
    slot        INTEGER NOT NULL,
    channel_id  TEXT REFERENCES channels(id) ON DELETE SET NULL,
    PRIMARY KEY (layout_id, slot)
);

CREATE TABLE users (
    id              TEXT PRIMARY KEY,
    username        TEXT NOT NULL UNIQUE COLLATE NOCASE,
    display_name    TEXT NOT NULL,
    role            TEXT NOT NULL,
    password_hash   TEXT NOT NULL, -- Argon2id PHC string, never plaintext
    disabled        INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL
);

CREATE TABLE grants (
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scope_kind  TEXT NOT NULL CHECK (scope_kind IN ('global', 'site', 'channel')),
    scope_id    TEXT NOT NULL DEFAULT '',
    action      TEXT NOT NULL,
    PRIMARY KEY (user_id, scope_kind, scope_id, action)
);

-- Append-only, hash-chained audit trail (PRD §4.8 / VMS-013).
CREATE TABLE audit_events (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    id          TEXT NOT NULL UNIQUE,
    at          TEXT NOT NULL,
    user_id     TEXT,
    username    TEXT,
    action      TEXT NOT NULL,
    target      TEXT NOT NULL,
    outcome     TEXT NOT NULL,
    detail      TEXT NOT NULL,
    prev_hash   TEXT NOT NULL,
    hash        TEXT NOT NULL
);
CREATE TRIGGER audit_no_update BEFORE UPDATE ON audit_events
BEGIN SELECT RAISE(ABORT, 'audit events are append-only'); END;
CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit_events
BEGIN SELECT RAISE(ABORT, 'audit events are append-only'); END;

CREATE TABLE export_jobs (
    id              TEXT PRIMARY KEY,
    channel_id      TEXT NOT NULL,
    requested_by    TEXT,
    range_start     TEXT NOT NULL,
    range_end       TEXT NOT NULL,
    state           TEXT NOT NULL,
    output_path     TEXT,
    sha256          TEXT,
    bytes           INTEGER,
    error           TEXT,
    created_at      TEXT NOT NULL,
    finished_at     TEXT
);

CREATE TABLE settings (
    key     TEXT PRIMARY KEY,
    value   TEXT NOT NULL
);
