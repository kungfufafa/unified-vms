//! Read the device identifier from a label photo. Other fields in the QR, including
//! verification codes, never leave this module. The one exception is an Imou camera's
//! safety code: it is the password the camera is reached with over P2P, so it is handed over
//! with the serial number, and only a P2P form the person chose fills it in.
//!
//! Reading a label decides nothing about how the device is reached: the brand picks which
//! label layouts are read, whether the photo came for a local device (`Hikvision`), its
//! legacy cloud connection (`HikConnect`) or P2P (`DahuaEasy4ip`).
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use vms_domain::{Vendor, validate_device_serial};

const MAX_SIDE: u32 = 2400;
const TOO_LARGE: &str = "This photo is too large. Crop it to the device label and try again.";
const UNREADABLE: &str = "Couldn't read the photo. Try a JPEG, PNG or WebP image.";
const NO_SERIAL: &str = "No device serial number found. Choose a clearer photo of the device QR or enter the SN manually.";
const MULTIPLE: &str = "More than one serial number found. Crop the photo to one device label.";

/// What a label photo gave.
#[derive(Clone, PartialEq, Eq)]
pub struct Label {
    pub serial: String,
    /// Imou only: the safety code in the same QR as the serial.
    pub code: Option<String>,
}

impl std::fmt::Debug for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Label(***)")
    }
}

/// Serial numbers found so far, each with the safety code of its QR.
type Found = BTreeMap<String, Option<String>>;

/// The label layouts of a brand family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Hikvision,
    Ezviz,
    Dahua,
    Imou,
}

/// The family whose labels a photo for `vendor` is read as: the brand, whatever connection
/// it is added with. `None` for brands without a label to read.
fn family(vendor: Vendor) -> Option<Family> {
    match vendor {
        Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount => {
            Some(Family::Hikvision)
        }
        Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount => Some(Family::Ezviz),
        Vendor::Dahua | Vendor::DahuaEasy4ip => Some(Family::Dahua),
        Vendor::Imou => Some(Family::Imou),
        Vendor::Onvif | Vendor::GenericRtsp => None,
    }
}

/// Whether a label photo can be read for `vendor`.
pub fn reads_labels(vendor: Vendor) -> bool {
    family(vendor).is_some()
}

pub fn scan(path: &Path, vendor: Vendor) -> Result<Label, &'static str> {
    let Some(family) = family(vendor) else {
        return Err(NO_SERIAL);
    };
    let metadata = path.metadata().map_err(|_| UNREADABLE)?;
    if !metadata.is_file() {
        return Err(UNREADABLE);
    }
    if metadata.len() > 64 * 1024 * 1024 {
        return Err(TOO_LARGE);
    }
    let file = std::fs::File::open(path).map_err(|_| UNREADABLE)?;
    let mut reader = BufReader::new(file);
    #[cfg(target_os = "macos")]
    {
        let head = reader.fill_buf().map_err(|_| UNREADABLE)?;
        if head.get(4..8) == Some(b"ftyp")
            && matches!(head.get(8..12), Some(b"heic" | b"heix" | b"mif1" | b"msf1"))
        {
            // ImageIO via the system converter supports iPhone HEIC photos. The private
            // temporary directory is removed on success and on error.
            let temp = tempfile::tempdir().map_err(|_| UNREADABLE)?;
            let png = temp.path().join("label.png");
            let output = std::process::Command::new("/usr/bin/sips")
                .args(["-Z", &MAX_SIDE.to_string(), "-s", "format", "png"])
                .arg(path)
                .arg("--out")
                .arg(&png)
                .output()
                .map_err(|_| UNREADABLE)?;
            if !output.status.success() {
                return Err(UNREADABLE);
            }
            let file = std::fs::File::open(png).map_err(|_| UNREADABLE)?;
            return scan_image(BufReader::new(file), family);
        }
    }
    scan_image(&mut reader, family)
}

fn scan_image(reader: impl BufRead + std::io::Seek, family: Family) -> Result<Label, &'static str> {
    let mut reader = ImageReader::new(reader)
        .with_guessed_format()
        .map_err(|_| UNREADABLE)?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    ) {
        return Err(UNREADABLE);
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|_| UNREADABLE)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > 64_000_000
        || decoder.total_bytes() > 256 * 1024 * 1024
    {
        return Err(TOO_LARGE);
    }
    let image = DynamicImage::from_decoder(decoder).map_err(|_| UNREADABLE)?;
    let gray = if width.max(height) > MAX_SIDE {
        image.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        image
    }
    .into_luma8();
    decode_plane(gray.width() as usize, gray.height() as usize, &gray, family)
}

pub fn scan_camera(vendor: Vendor, active: std::sync::Weak<()>) -> Result<Label, &'static str> {
    use std::time::{Duration, Instant};
    use vms_media::LabelCamera;
    let family = family(vendor).ok_or(NO_SERIAL)?;
    if active.strong_count() == 0 {
        return Err(NO_SERIAL);
    }
    let camera = LabelCamera::open()
        .ok_or("Camera unavailable. Check permission or choose a label photo.")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while active.strong_count() > 0 && Instant::now() < deadline {
        if let Some(pixels) = camera.poll()? {
            match decode_plane(LabelCamera::WIDTH, LabelCamera::HEIGHT, &pixels, family) {
                Err(NO_SERIAL) => std::thread::sleep(Duration::from_millis(90)),
                other => return other,
            }
        }
    }
    Err(NO_SERIAL)
}

// Finder ordering makes a reflection a transpose of the sampled QR grid.
// Retry each symbol separately so a readable neighbour cannot hide a second serial.
fn decode_symbol(mut code: quircs::Code) -> Option<quircs::Data> {
    if let Ok(data) = code.decode() {
        return Some(data);
    }
    let side = usize::try_from(code.size).ok()?;
    if !(21..=177).contains(&side) {
        return None;
    }
    let original = code.cell_bitmap;
    code.cell_bitmap.fill(0);
    for y in 0..side {
        for x in 0..side {
            let src = y * side + x;
            let dst = x * side + y;
            let bit = (original[src / 8] >> (src % 8)) & 1;
            code.cell_bitmap[dst / 8] |= bit << (dst % 8);
        }
    }
    code.decode().ok()
}

fn decode_plane(
    width: usize,
    height: usize,
    pixels: &[u8],
    family: Family,
) -> Result<Label, &'static str> {
    let mut decoder = quircs::Quirc::default();
    let mut serials = Found::new();
    let mut others = Found::new();
    for code in decoder.identify(width, height, pixels).flatten() {
        if let Some(data) = decode_symbol(code)
            && let Ok(payload) = std::str::from_utf8(&data.payload)
        {
            read_payload(payload, family, &mut serials);
            // Check for competing labels without taking a safety code from another family.
            // Dahua and Imou use the same serial layouts.
            for other in [Family::Hikvision, Family::Ezviz, Family::Dahua] {
                if other != family && !(other == Family::Dahua && family == Family::Imou) {
                    read_payload(payload, other, &mut others);
                }
            }
            if serials.len() > 1 || others.len() > 1 {
                return Err(MULTIPLE);
            }
        }
    }
    if !serials.is_empty() && others.keys().any(|sn| !serials.contains_key(sn)) {
        return Err(MULTIPLE);
    }
    match serials.len() {
        0 => Err(NO_SERIAL),
        1 => serials
            .pop_first()
            .map(|(serial, code)| Label { serial, code })
            .ok_or(NO_SERIAL),
        _ => Err(MULTIPLE),
    }
}

fn read_payload(text: &str, family: Family, serials: &mut Found) {
    let text = text.trim();
    let mut add_with = |value: &str, code: Option<&str>| {
        let sn = value.trim();
        if validate_device_serial(sn).is_ok() {
            let found = serials.entry(sn.to_ascii_uppercase()).or_default();
            if let Some(code) = code {
                *found = Some(code.to_string());
            }
        }
    };
    let mut add = |value: &str| add_with(value, None);
    // The device card DMSS shares ("Share device" › QR): gzip in base64 over a JSON list
    // whose "ip" holds the serial of a device added by serial number.
    if matches!(family, Family::Dahua | Family::Imou)
        && let Some(card) = dmss_card(text)
    {
        let devices = match card {
            serde_json::Value::Array(devices) => devices,
            device => vec![device],
        };
        for device in &devices {
            if let Some(sn) = device["ip"].as_str()
                && (8..=32).contains(&sn.len())
                && sn.bytes().all(|b| b.is_ascii_alphanumeric())
                && sn.bytes().any(|b| b.is_ascii_alphabetic())
            {
                add(sn);
            }
        }
        return;
    }

    // The bare QR on the recorder's P2P screen. A short verification code or
    // a hyphenated camera model on the same label is not a bare serial.
    if text.bytes().all(|b| b.is_ascii_alphanumeric())
        && text.bytes().any(|b| b.is_ascii_digit())
        && match family {
            Family::Hikvision | Family::Ezviz => text.len() == 9,
            Family::Dahua | Family::Imou => (8..=32).contains(&text.len()),
        }
    {
        add(text);
        return;
    }

    let hosts: &[&str] = match family {
        Family::Hikvision => &["hik-connect.com", "hikvision.com", "ys7.com"],
        Family::Ezviz => &["ezvizlife.com", "ezviz.com", "ys7.com"],
        Family::Dahua | Family::Imou => &["easy4ip.com", "imoulife.com", "lechange.com"],
    };
    let mut words = text.split_ascii_whitespace();
    let header = words.next().unwrap_or_default().trim_end_matches('/');
    let address = header
        .strip_prefix("https://")
        .or_else(|| header.strip_prefix("http://"))
        .unwrap_or(header);
    let host = address
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let vendor_host = hosts.iter().any(|name| {
        host == *name
            || host
                .strip_suffix(name)
                .is_some_and(|prefix| prefix.ends_with('.'))
    });
    if vendor_host {
        if let Some((_, query)) = address.split_once('?') {
            for pair in query.split('#').next().unwrap_or_default().split('&') {
                if let Some((key, value)) = pair.split_once('=')
                    && serial_key(key)
                {
                    add(value);
                }
            }
        } else if address.eq_ignore_ascii_case(&host)
            && let Some(sn) = words.next()
        {
            // Hikvision and EZVIZ label layout: service domain, SN, then optional
            // verification code and model on separate lines.
            add(sn);
        }
        return;
    }

    // Dahua stickers can use unquoted keys and values: {SN:...,DT:...,SC:...}.
    // Only explicitly named serial fields are considered.
    let fields = text
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(text);
    let fields = || {
        fields.split([',', ';', '\n', '\r']).filter_map(|field| {
            let (key, value) = field.split_once([':', '='])?;
            Some((key.trim().trim_matches('"'), value.trim().trim_matches('"')))
        })
    };
    // An Imou camera's safety code ("SC") is its password.
    let code = fields()
        .find(|(key, _)| family == Family::Imou && key.eq_ignore_ascii_case("sc"))
        .map(|(_, code)| code)
        .filter(|code| {
            (4..=32).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    for (key, value) in fields() {
        if serial_key(key) {
            add_with(value, code);
        }
    }
}

/// The JSON inside a DMSS device card, at most 64 KiB of it.
fn dmss_card(text: &str) -> Option<serde_json::Value> {
    use base64::Engine;
    use std::io::Read;
    if !text.starts_with("H4sI") {
        return None;
    }
    let packed = base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()?;
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(packed.as_slice())
        .take(64 * 1024)
        .read_to_end(&mut json)
        .ok()?;
    serde_json::from_slice(&json).ok()
}

fn serial_key(key: &str) -> bool {
    [
        "sn",
        "s/n",
        "serial",
        "serialnumber",
        "deviceserial",
        "devicesn",
    ]
    .iter()
    .any(|k| key.eq_ignore_ascii_case(k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma, imageops};
    use qrcode::{Color, QrCode};

    fn qr(payload: &str) -> GrayImage {
        let code = QrCode::new(payload).unwrap();
        let side = (code.width() + 8) as u32 * 5;
        GrayImage::from_fn(side, side, |x, y| {
            let x = (x / 5) as usize;
            let y = (y / 5) as usize;
            let dark = (4..4 + code.width()).contains(&x)
                && (4..4 + code.width()).contains(&y)
                && code[(x - 4, y - 4)] == Color::Dark;
            Luma([if dark { 0 } else { 255 }])
        })
    }

    #[test]
    fn mirrored_camera_label_is_read_and_competing_labels_are_rejected() {
        let mut frame = GrayImage::from_pixel(960, 540, Luma([255]));
        let label = imageops::flip_horizontal(&qr("www.hik-connect.com\r\nX12345678"));
        imageops::overlay(&mut frame, &label, 30, 40);
        let scan = |frame: &GrayImage| decode_plane(960, 540, frame, Family::Hikvision);
        assert_eq!(scan(&frame).unwrap().serial, "X12345678");
        imageops::overlay(&mut frame, &qr("www.hik-connect.com\r\nX12345679"), 500, 40);
        assert_eq!(scan(&frame).unwrap_err(), MULTIPLE);
    }

    #[test]
    fn camera_plane_recognizes_one_label_and_a_cancelled_scan_never_opens_hardware() {
        use vms_media::LabelCamera;
        let mut frame = GrayImage::from_pixel(
            LabelCamera::WIDTH as u32,
            LabelCamera::HEIGHT as u32,
            Luma([255]),
        );
        let label = qr("www.hik-connect.com\r\nX12345678");
        imageops::overlay(&mut frame, &label, 280, 200);
        let found = decode_plane(
            LabelCamera::WIDTH,
            LabelCamera::HEIGHT,
            &frame,
            Family::Hikvision,
        )
        .unwrap();
        assert_eq!(found.serial, "X12345678");
        assert!(!format!("{found:?}").contains(&found.serial));
        assert!(scan_camera(Vendor::Hikvision, std::sync::Weak::new()).is_err());
    }

    #[test]
    fn reads_rotated_label_photos_for_each_brand() {
        let temp = tempfile::tempdir().unwrap();
        for (vendor, payload, serial, code, filename) in [
            (
                Vendor::DahuaEasy4ip,
                "{SN:5TEST00ABC10042,DT:IPC-A22EP,SC:XX112233,NC:01}",
                "5TEST00ABC10042",
                None,
                "dahua.jpg",
            ),
            (
                Vendor::Imou,
                "{SN:7TEST00IMOU1042,DT:IPC-C22EP-imou,SC:AB123456,NC:005}",
                "7TEST00IMOU1042",
                Some("AB123456"),
                "imou.jpg",
            ),
            (
                Vendor::HikConnect,
                "www.hik-connect.com\r\nX12345678",
                "X12345678",
                None,
                "hik.png",
            ),
            (
                Vendor::EzvizCloud,
                "www.ezvizlife.com\nY87654321\nABCDEF\nCS-CAMERA",
                "Y87654321",
                None,
                "ezviz.webp",
            ),
        ] {
            let path = temp.path().join(filename);
            let pixels = imageops::rotate90(&qr(payload));
            DynamicImage::ImageLuma8(pixels)
                .into_rgb8()
                .save(&path)
                .unwrap();
            assert_eq!(
                scan(&path, vendor),
                Ok(Label {
                    serial: serial.to_string(),
                    code: code.map(str::to_string),
                })
            );
        }
    }

    /// The guided Add device reads labels by brand: the same layouts as the serial
    /// connections, without choosing one of them.
    #[test]
    fn reads_labels_by_brand_without_a_transport() {
        let temp = tempfile::tempdir().unwrap();
        for (brand, legacy, payload, serial) in [
            (
                Vendor::Hikvision,
                Vendor::HikConnect,
                "www.hik-connect.com\r\nX12345678",
                "X12345678",
            ),
            (
                Vendor::Ezviz,
                Vendor::EzvizCloud,
                "www.ezvizlife.com\nY87654321\nABCDEF\nCS-CAMERA",
                "Y87654321",
            ),
            (
                Vendor::Dahua,
                Vendor::DahuaEasy4ip,
                "{SN:5TEST00ABC10042,DT:IPC-A22EP,SC:XX112233,NC:01}",
                "5TEST00ABC10042",
            ),
        ] {
            let path = temp.path().join(format!("{}.png", brand.as_str()));
            qr(payload).save(&path).unwrap();
            assert!(reads_labels(brand));
            let read = scan(&path, brand);
            assert_eq!(read, scan(&path, legacy), "{brand:?}");
            assert_eq!(
                read,
                Ok(Label {
                    serial: serial.into(),
                    code: None,
                })
            );
        }
        assert!(!reads_labels(Vendor::Onvif));
        assert!(!reads_labels(Vendor::GenericRtsp));
    }

    #[test]
    fn a_label_of_another_brand_gives_no_serial() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("hik.png");
        qr("www.hik-connect.com\r\nX12345678").save(&path).unwrap();
        assert_eq!(scan(&path, Vendor::Dahua), Err(NO_SERIAL));
        assert_eq!(scan(&path, Vendor::Imou), Err(NO_SERIAL));
        assert_eq!(scan(&path, Vendor::Onvif), Err(NO_SERIAL));
        let imou = temp.path().join("imou.png");
        qr("{SN:7TEST00IMOU1042,SC:AB123456}").save(&imou).unwrap();
        // The safety code is only ever read for Imou.
        assert_eq!(
            scan(&imou, Vendor::Dahua),
            Ok(Label {
                serial: "7TEST00IMOU1042".into(),
                code: None,
            })
        );
        assert_eq!(
            scan(&imou, Vendor::Imou).map(|label| label.code),
            Ok(Some("AB123456".into()))
        );
    }

    #[test]
    fn two_labels_in_one_photo_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("two.png");
        let first = qr("{SN:5TEST00ABC10042,SC:XX112233}");
        let second = qr("{SN:5TEST00ABC10043,SC:XX112234}");
        let mut photo = GrayImage::from_pixel(
            first.width() + second.width(),
            first.height().max(second.height()),
            Luma([255]),
        );
        imageops::replace(&mut photo, &first, 0, 0);
        imageops::replace(&mut photo, &second, i64::from(first.width()), 0);
        photo.save(&path).unwrap();
        for brand in [Vendor::Dahua, Vendor::Imou] {
            assert_eq!(scan(&path, brand), Err(MULTIPLE));
        }
    }

    #[test]
    fn skips_download_codes_and_rejects_ambiguous_photos() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("label.png");
        let device = qr("X12345678");
        let found = || {
            Ok(Label {
                serial: "X12345678".to_string(),
                code: None,
            })
        };
        for (second, expected) in [
            ("https://www.hik-connect.com/download", found()),
            ("www.hik-connect.com X12345678", found()),
            ("X12345679", Err(MULTIPLE)),
            ("www.ezvizlife.com Y87654321", Err(MULTIPLE)),
        ] {
            let second = qr(second);
            let mut photo = GrayImage::from_pixel(
                device.width() + second.width(),
                device.height().max(second.height()),
                Luma([255]),
            );
            imageops::replace(&mut photo, &device, 0, 0);
            imageops::replace(&mut photo, &second, i64::from(device.width()), 0);
            photo.save(&path).unwrap();
            assert_eq!(scan(&path, Vendor::HikConnect), expected);
        }
        imageops::blur(&device, 30.).save(&path).unwrap();
        assert_eq!(scan(&path, Vendor::HikConnect), Err(NO_SERIAL));
        std::fs::write(&path, b"invalid photo").unwrap();
        assert_eq!(scan(&path, Vendor::HikConnect), Err(UNREADABLE));
    }

    #[test]
    fn reads_the_serial_from_a_dmss_device_card() {
        use base64::Engine;
        use std::io::Write;
        let card = |json: &str| {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gz.write_all(json.as_bytes()).unwrap();
            base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap())
        };
        for (json, expected) in [
            (
                r#"[{"deviceType":0,"ip":"5TEST00ABC10042","port":"37777","deviceName":"Toko","userName":"admin","passWord":"secret"}]"#,
                Some("5TEST00ABC10042"),
            ),
            // Added by address in DMSS: no serial to read.
            (r#"[{"ip":"192.168.1.108","port":"37777"}]"#, None),
            (r#"[{"ip":"1234567890"}]"#, None),
            (r#"{"sn":"5TEST00ABC10042"}"#, None),
        ] {
            let mut serials = Found::new();
            read_payload(&card(json), Family::Imou, &mut serials);
            assert_eq!(
                serials.into_keys().collect::<Vec<_>>(),
                expected.into_iter().collect::<Vec<_>>(),
                "{json}"
            );
        }
        let mut serials = Found::new();
        read_payload("H4sIAAAA-not-a-card", Family::Dahua, &mut serials);
        assert!(serials.is_empty());
    }

    #[test]
    fn only_reads_serial_fields_from_structured_codes() {
        for (payload, expected) in [
            (
                r#"{"SN":"5TEST00ABC10042","SC":"LC123456"}"#,
                Some("5TEST00ABC10042"),
            ),
            (
                "https://www.imoulife.com/add?deviceSerial=5TEST00ABC10042&code=LC123456",
                Some("5TEST00ABC10042"),
            ),
            ("https://example.org/add?sn=5TEST00ABC10042", None),
            ("https://imoulife.com.other.test/?sn=5TEST00ABC10042", None),
            ("www.hik-connect.com X12345678", None),
            ("{SC:LC123456,DT:TEST12345}", None),
            ("ABCDEF", None),
        ] {
            let mut serials = Found::new();
            read_payload(payload, Family::Dahua, &mut serials);
            assert_eq!(
                serials.into_iter().collect::<Vec<_>>(),
                expected
                    .into_iter()
                    .map(|sn| (sn.to_string(), None))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn reads_the_safety_code_of_an_imou_label_only() {
        for (payload, vendor, expected) in [
            (
                r#"{"SN":"5TEST00ABC10042","SC":"LC123456"}"#,
                Vendor::Imou,
                Some("LC123456"),
            ),
            (
                "{SC:lc123456,SN:5TEST00ABC10042}",
                Vendor::Imou,
                Some("lc123456"),
            ),
            ("{SN:5TEST00ABC10042,DT:IPC-C22EP}", Vendor::Imou, None),
            ("{SN:5TEST00ABC10042,SC:a b}", Vendor::Imou, None),
            ("{SN:5TEST00ABC10042,SC:}", Vendor::Imou, None),
            (
                "{SN:5TEST00ABC10042,SC:LC123456}",
                Vendor::DahuaEasy4ip,
                None,
            ),
        ] {
            let mut serials = Found::new();
            read_payload(payload, family(vendor).unwrap(), &mut serials);
            assert_eq!(
                serials.into_iter().collect::<Vec<_>>(),
                vec![("5TEST00ABC10042".to_string(), expected.map(str::to_string))],
                "{payload}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_an_iphone_format_photo() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("source.png");
        let heic = dir.path().join("photo.heic");
        DynamicImage::ImageLuma8(qr("X12345678"))
            .into_rgb8()
            .save(&png)
            .unwrap();
        let result = std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "heic"])
            .arg(png)
            .arg("--out")
            .arg(&heic)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(
            scan(&heic, Vendor::HikConnect).map(|label| label.serial),
            Ok("X12345678".into())
        );
    }
}
