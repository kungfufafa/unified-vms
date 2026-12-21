ALTER TABLE channels ADD COLUMN onvif_source_token TEXT
    CHECK (onvif_source_token IS NULL OR length(onvif_source_token) > 0);

CREATE UNIQUE INDEX channels_onvif_source_token
    ON channels (device_id, onvif_source_token)
    WHERE onvif_source_token IS NOT NULL;
