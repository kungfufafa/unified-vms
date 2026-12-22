-- The address a linked account tells for a camera on its own network. route_vendor and
-- route_host may lead over the vendor's relay instead.
ALTER TABLE vendor_account_cameras ADD COLUMN local_vendor TEXT;
ALTER TABLE vendor_account_cameras ADD COLUMN local_host TEXT
    CHECK ((local_vendor IS NULL) = (local_host IS NULL));
