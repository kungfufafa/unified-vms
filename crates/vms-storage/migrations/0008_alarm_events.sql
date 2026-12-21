CREATE TABLE events (
    id              TEXT PRIMARY KEY,
    site_id         TEXT NOT NULL,
    device_id       TEXT NOT NULL,
    channel_id      TEXT NOT NULL,
    channel_number  INTEGER NOT NULL,
    camera          TEXT NOT NULL,
    device          TEXT NOT NULL,
    kind            TEXT NOT NULL,
    severity        TEXT NOT NULL CHECK (severity IN ('info', 'high')),
    first_at        TEXT NOT NULL,
    last_at         TEXT NOT NULL,
    payload         TEXT NOT NULL,
    ack_user_id     TEXT,
    ack_username    TEXT,
    ack_at          TEXT,
    CHECK ((ack_at IS NULL AND ack_user_id IS NULL AND ack_username IS NULL)
        OR (ack_at IS NOT NULL AND ack_user_id IS NOT NULL AND ack_username IS NOT NULL))
);
CREATE INDEX events_history ON events(first_at DESC, id DESC);
CREATE INDEX events_site_history ON events(site_id, first_at DESC, id DESC);
CREATE INDEX events_camera_history ON events(channel_id, first_at DESC, id DESC);
CREATE INDEX events_repeats ON events(channel_id, kind, last_at DESC);

CREATE TABLE notification_schedules (
    site_id         TEXT REFERENCES sites(id) ON DELETE CASCADE,
    channel_id      TEXT REFERENCES channels(id) ON DELETE CASCADE,
    weekday         INTEGER NOT NULL CHECK (weekday BETWEEN 0 AND 6),
    start_minute    INTEGER NOT NULL CHECK (start_minute BETWEEN 0 AND 1439),
    end_minute      INTEGER NOT NULL CHECK (end_minute BETWEEN 0 AND 1440),
    CHECK ((site_id IS NULL) <> (channel_id IS NULL)),
    CHECK (start_minute <> end_minute)
);
CREATE INDEX notification_schedules_site ON notification_schedules(site_id);
CREATE INDEX notification_schedules_channel ON notification_schedules(channel_id);

CREATE TABLE notification_mutes (
    site_id         TEXT REFERENCES sites(id) ON DELETE CASCADE,
    channel_id      TEXT REFERENCES channels(id) ON DELETE CASCADE,
    starts_at       TEXT NOT NULL,
    ends_at         TEXT CHECK (ends_at > starts_at),
    CHECK ((site_id IS NULL) <> (channel_id IS NULL))
);
CREATE INDEX notification_mutes_site ON notification_mutes(site_id);
CREATE INDEX notification_mutes_channel ON notification_mutes(channel_id);
