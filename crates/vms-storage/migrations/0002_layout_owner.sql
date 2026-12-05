-- Personal layouts: NULL owner = shared layout managed by administrators.
ALTER TABLE layouts ADD COLUMN owner_id TEXT REFERENCES users(id) ON DELETE CASCADE;
