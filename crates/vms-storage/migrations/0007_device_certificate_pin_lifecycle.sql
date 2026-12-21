CREATE VIEW orphan_device_certificate_pins AS
    SELECT host, port, sha256 FROM device_certificate_pins AS pin
    WHERE NOT EXISTS (
        SELECT 1 FROM devices AS d
        WHERE d.https = 1 AND d.vendor IN ('onvif', 'hikvision', 'dahua')
          AND lower(trim(d.host, '[]')) = pin.host AND d.http_port = pin.port
    );

CREATE TRIGGER retire_certificate_pin_after_device_delete
AFTER DELETE ON devices
WHEN OLD.https = 1 AND OLD.vendor IN ('onvif', 'hikvision', 'dahua')
BEGIN
    DELETE FROM device_certificate_pins
      WHERE host = lower(trim(OLD.host, '[]')) AND port = OLD.http_port
        AND EXISTS (SELECT 1 FROM orphan_device_certificate_pins AS o
                    WHERE o.host = device_certificate_pins.host AND o.port = device_certificate_pins.port);
END;

CREATE TRIGGER retire_certificate_pin_after_device_update
AFTER UPDATE OF host, http_port, https, vendor ON devices
WHEN OLD.https = 1 AND OLD.vendor IN ('onvif', 'hikvision', 'dahua')
BEGIN
    DELETE FROM device_certificate_pins
      WHERE host = lower(trim(OLD.host, '[]')) AND port = OLD.http_port
        AND EXISTS (SELECT 1 FROM orphan_device_certificate_pins AS o
                    WHERE o.host = device_certificate_pins.host AND o.port = device_certificate_pins.port);
END;
