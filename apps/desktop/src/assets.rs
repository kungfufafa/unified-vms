//! Icons (lucide, ISC, see assets/icons/LICENSE-lucide) and the app logo, compiled into the
//! binary and served to GPUI's `svg()` / `img()` by path.
use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! icons {
    ($($name:ident => $file:literal),* $(,)?) => {
        $(pub const $name: &str = concat!("icons/", $file);)*
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $file), include_bytes!(concat!("../assets/icons/", $file))),)*
        ];
    };
}

icons! {
    ICON_EYE => "eye.svg",
    ICON_EYE_OFF => "eye-off.svg",
    ICON_CHECK => "check.svg",
    ICON_PLUS => "plus.svg",
    ICON_X => "x.svg",
    ICON_PENCIL => "pencil.svg",
    ICON_USERS => "users.svg",
    ICON_AUDIT => "scroll-text.svg",
    ICON_LOG_OUT => "log-out.svg",
    ICON_GRID_1 => "square.svg",
    ICON_GRID_4 => "grid-2x2.svg",
    ICON_GRID_9 => "grid-3x3.svg",
    ICON_GRID_16 => "grid-4x4.svg",
    ICON_PLAY => "play.svg",
    ICON_PAUSE => "pause.svg",
    ICON_CAMERA => "camera.svg",
    ICON_MOVE => "move.svg",
    ICON_ZOOM => "zoom-in.svg",
    ICON_MINUS => "minus.svg",
    ICON_BELL => "bell.svg",
    ICON_VOLUME => "volume-2.svg",
    ICON_VOLUME_OFF => "volume-x.svg",
    ICON_MIC => "mic.svg",
    ICON_DOWNLOAD => "download.svg",
    ICON_PROBE => "refresh-cw.svg",
    ICON_VIDEO => "video.svg",
    ICON_GROUP => "folder-open.svg",
    ICON_DEVICE => "server.svg",
    ICON_TRASH => "trash-2.svg",
    ICON_SETTINGS => "settings-2.svg",
    ICON_ERROR => "circle-alert.svg",
    ICON_WARN => "triangle-alert.svg",
    ICON_LOADER => "loader-circle.svg",
    ICON_INFO => "info.svg",
    ICON_CHEVRON_LEFT => "chevron-left.svg",
    ICON_CHEVRON_DOWN => "chevron-down.svg",
    ICON_CHEVRON_RIGHT => "chevron-right.svg",
    ICON_ARROW_UP => "arrow-up.svg",
    ICON_ARROW_DOWN => "arrow-down.svg",
    ICON_ARROW_LEFT => "arrow-left.svg",
    ICON_ARROW_RIGHT => "arrow-right.svg",
    ICON_LOCK => "lock.svg",
    ICON_LOCK_OPEN => "lock-open.svg",
    ICON_SETUP => "arrow-left-right.svg",
    ICON_COPY => "copy.svg",
    ICON_KEY => "key-round.svg",
    ICON_SUN => "sun.svg",
    ICON_MOON => "moon.svg",
    ICON_ACTIVITY => "activity.svg",
    ICON_SHIELD_ALERT => "shield-alert.svg",
    ICON_SHIELD_CHECK => "shield-check.svg",
    ICON_COMMAND => "command.svg",
    ICON_MAXIMIZE => "maximize-2.svg",
    ICON_MINIMIZE => "minimize-2.svg",
    ICON_PANEL_LEFT_CLOSE => "panel-left-close.svg",
    ICON_PANEL_LEFT_OPEN => "panel-left-open.svg",
    ICON_PANEL_RIGHT => "panel-right.svg",
    ICON_HISTORY => "history.svg",
    ICON_SLIDERS => "sliders-horizontal.svg",
    ICON_CSV => "file-spreadsheet.svg",
    ICON_SEARCH => "search.svg",
    ICON_CALENDAR => "calendar.svg",
    ICON_KEYBOARD => "keyboard.svg",
    ICON_HARD_DRIVE => "hard-drive.svg",
    ICON_BELL_OFF => "bell-off.svg",
}

pub const LOGO: &str = "brand/unified-vms.png";
const LOGO_BYTES: &[u8] = include_bytes!("../../../packaging/icons/unified-vms.png");
pub const AUTH_ART_CONTROL_ROOM: &str = "brand/auth-control-room.jpg";
const AUTH_ART_CONTROL_ROOM_BYTES: &[u8] = include_bytes!("../assets/auth-control-room.jpg");
pub const AUTH_ART_VAULT: &str = "brand/auth-uvms-vault.jpg";
const AUTH_ART_VAULT_BYTES: &[u8] = include_bytes!("../assets/auth-uvms-vault.jpg");

macro_rules! brands {
    ($($name:ident => $file:literal),* $(,)?) => {
        $(pub const $name: &str = concat!("brands/", $file);)*
        const BRAND_ASSETS: &[(&str, &[u8])] = &[
            $((concat!("brands/", $file), include_bytes!(concat!("../assets/brands/", $file))),)*
        ];
    };
}

brands! {
    BRAND_HIKVISION_LIGHT => "hikvision-light.svg",
    BRAND_HIKVISION_DARK => "hikvision-dark.svg",
    BRAND_DAHUA_LIGHT => "dahua-light.svg",
    BRAND_DAHUA_DARK => "dahua-dark.svg",
    BRAND_EZVIZ_LIGHT => "ezviz-light.png",
    BRAND_EZVIZ_DARK => "ezviz-dark.png",
    BRAND_IMOU_LIGHT => "imou-light.svg",
    BRAND_IMOU_DARK => "imou-dark.svg",
}

pub fn vendor_logo(vendor: vms_domain::Vendor, light: bool) -> Option<&'static str> {
    use vms_domain::Vendor;
    match vendor {
        Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount => Some(if light {
            BRAND_HIKVISION_LIGHT
        } else {
            BRAND_HIKVISION_DARK
        }),
        Vendor::Dahua | Vendor::DahuaEasy4ip => Some(if light {
            BRAND_DAHUA_LIGHT
        } else {
            BRAND_DAHUA_DARK
        }),
        Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount => Some(if light {
            BRAND_EZVIZ_LIGHT
        } else {
            BRAND_EZVIZ_DARK
        }),
        Vendor::Imou => Some(if light {
            BRAND_IMOU_LIGHT
        } else {
            BRAND_IMOU_DARK
        }),
        Vendor::GenericRtsp | Vendor::Onvif => None,
    }
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            LOGO => Ok(Some(Cow::Borrowed(LOGO_BYTES))),
            AUTH_ART_CONTROL_ROOM => Ok(Some(Cow::Borrowed(AUTH_ART_CONTROL_ROOM_BYTES))),
            AUTH_ART_VAULT => Ok(Some(Cow::Borrowed(AUTH_ART_VAULT_BYTES))),
            _ => Ok(ICONS
                .iter()
                .chain(BRAND_ASSETS.iter())
                .find(|(p, _)| *p == path)
                .map(|(_, bytes)| Cow::Borrowed(*bytes))),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .chain(BRAND_ASSETS.iter())
            .map(|(p, _)| *p)
            .chain([LOGO, AUTH_ART_CONTROL_ROOM, AUTH_ART_VAULT])
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Assets, BRAND_ASSETS, vendor_logo};
    use gpui::AssetSource;
    use vms_domain::Vendor;

    #[test]
    fn brand_logo_assets_load_cleanly_for_all_vendors() {
        let listed = Assets.list("brands/").unwrap();
        assert_eq!(listed.len(), 8);
        for (path, _) in BRAND_ASSETS {
            let bytes = Assets.load(path).unwrap().unwrap();
            assert!(!bytes.is_empty(), "empty asset: {path}");
            if path.ends_with(".svg") {
                let text = std::str::from_utf8(&bytes).unwrap();
                assert!(text.starts_with("<svg "), "invalid svg root: {path}");
            } else {
                assert!(
                    bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "invalid png: {path}"
                );
            }
        }
        for path in [
            super::LOGO,
            super::AUTH_ART_CONTROL_ROOM,
            super::AUTH_ART_VAULT,
        ] {
            let bytes = Assets.load(path).unwrap().unwrap();
            assert!(!bytes.is_empty(), "empty artwork/logo asset: {path}");
        }
        for vendor in Vendor::ALL {
            for light in [true, false] {
                match vendor_logo(vendor, light) {
                    Some(path) => assert!(Assets.load(path).unwrap().is_some()),
                    None => assert!(matches!(vendor, Vendor::GenericRtsp | Vendor::Onvif)),
                }
            }
        }
    }
}
