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
const AUTH_ART_CONTROL_ROOM_BYTES: &[u8] =
    include_bytes!("../../../design/assets/auth-02-1-control-room.jpg");
pub const AUTH_ART_VAULT: &str = "brand/auth-uvms-vault.jpg";
const AUTH_ART_VAULT_BYTES: &[u8] =
    include_bytes!("../../../design/assets/auth-02-2-uvms-vault.jpg");

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            LOGO => Ok(Some(Cow::Borrowed(LOGO_BYTES))),
            AUTH_ART_CONTROL_ROOM => Ok(Some(Cow::Borrowed(AUTH_ART_CONTROL_ROOM_BYTES))),
            AUTH_ART_VAULT => Ok(Some(Cow::Borrowed(AUTH_ART_VAULT_BYTES))),
            _ => Ok(ICONS
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, bytes)| Cow::Borrowed(*bytes))),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .map(|(p, _)| *p)
            .chain([LOGO, AUTH_ART_CONTROL_ROOM, AUTH_ART_VAULT])
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}
