-- Allow 4x4 (16-tile) saved layouts while preserving all existing layouts and slots.
CREATE TABLE layouts_new (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    site_id     TEXT REFERENCES sites(id) ON DELETE CASCADE,
    grid_cells  INTEGER NOT NULL CHECK (grid_cells IN (1, 4, 9, 16)),
    updated_at  TEXT NOT NULL,
    owner_id    TEXT REFERENCES users(id) ON DELETE CASCADE
);
INSERT INTO layouts_new (id, name, site_id, grid_cells, updated_at, owner_id)
SELECT id, name, site_id, grid_cells, updated_at, owner_id FROM layouts;

CREATE TABLE layout_slots_new (
    layout_id   TEXT NOT NULL REFERENCES layouts_new(id) ON DELETE CASCADE,
    slot        INTEGER NOT NULL,
    channel_id  TEXT REFERENCES channels(id) ON DELETE SET NULL,
    PRIMARY KEY (layout_id, slot)
);
INSERT INTO layout_slots_new (layout_id, slot, channel_id)
SELECT layout_id, slot, channel_id FROM layout_slots;

DROP TABLE layout_slots;
DROP TABLE layouts;
ALTER TABLE layouts_new RENAME TO layouts;
ALTER TABLE layout_slots_new RENAME TO layout_slots;
