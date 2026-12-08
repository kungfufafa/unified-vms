//! Talking to a device: the sound of this computer's microphone goes out over one HTTP
//! request that stays open (Hikvision `TwoWayAudio`, Dahua `audio.cgi?action=postAudio`),
//! over the device's plain HTTP port on the local network. An Imou camera has no web API
//! and takes the sound on its video port instead (see [`crate::backchannel`]), over P2P.

use std::io::Write;
use std::net::TcpStream;
use vms_domain::{Channel, DeviceProblem, TalkCodec, Vendor, VmsError, VmsResult};

use crate::{DeviceContext, xml};

/// Whether devices of this brand can be talked to here.
pub fn talk_supported(vendor: Vendor) -> bool {
    matches!(vendor, Vendor::Hikvision | Vendor::Dahua | Vendor::Imou)
}

/// Where the sound goes.
enum Wire {
    /// The body of an HTTP request that stays open.
    Upload(TcpStream),
    /// RTP on the camera's video connection.
    Backchannel(crate::backchannel::Line),
}

/// An open line to a device's speaker. Holds no credential.
pub struct TalkLine {
    /// How the device wants the sound.
    pub codec: TalkCodec,
    wire: Wire,
    /// What to PUT once the talk is over, for a device that wants to be told.
    close_path: Option<String>,
}

impl TalkLine {
    /// Sends sound in the line's codec.
    pub fn send(&mut self, sound: &[u8]) -> std::io::Result<()> {
        match &mut self.wire {
            Wire::Upload(writer) => writer.write_all(sound),
            Wire::Backchannel(line) => line.send(sound),
        }
    }

    /// Ends the talk and tells the device, where it wants to be told. Signs in once more
    /// for that.
    pub fn close(self, ctx: &DeviceContext) -> VmsResult<()> {
        match self.wire {
            Wire::Upload(writer) => {
                let _ = writer.shutdown(std::net::Shutdown::Both);
            }
            Wire::Backchannel(line) => line.close(),
        }
        if let Some(path) = &self.close_path {
            ctx.put_xml(path, "")?;
        }
        Ok(())
    }
}

/// The codec a Hikvision `TwoWayAudioChannel` names, when it is one this app can send.
fn hikvision_codec(name: &str) -> Option<TalkCodec> {
    match name.trim().to_ascii_lowercase().as_str() {
        "g.711ulaw" => Some(TalkCodec::G711U),
        "g.711alaw" => Some(TalkCodec::G711A),
        _ => None,
    }
}

/// Opens the talk channel of a Hikvision device. It is the device's own audio output: on
/// a recorder that is the recorder's speaker, not the camera's.
pub(crate) fn open_hikvision(ctx: &DeviceContext) -> VmsResult<TalkLine> {
    let list = ctx.get("/ISAPI/System/TwoWayAudio/channels")?;
    let id = xml::text(&list.body, "id")
        .and_then(|t| t.parse::<u32>().ok())
        .unwrap_or(1);
    let named = xml::text(&list.body, "audioCompressionType").unwrap_or_default();
    let codec = hikvision_codec(&named).ok_or_else(|| {
        VmsError::device(
            DeviceProblem::ApiUnavailable,
            "the device takes talk sound in a format this app can't send (only G.711)",
        )
    })?;
    let base = format!("/ISAPI/System/TwoWayAudio/channels/{id}");
    let close_path = format!("{base}/close");
    ctx.put_xml(&format!("{base}/open"), "")?;
    let headers = [
        ("Content-Type", "application/octet-stream"),
        ("Content-Length", "0"),
    ];
    match ctx.open_upload("PUT", &format!("{base}/audioData"), &headers) {
        Ok(writer) => Ok(TalkLine {
            codec,
            wire: Wire::Upload(writer),
            close_path: Some(close_path),
        }),
        Err(e) => {
            // The opened channel would block the next talk. A device that just refused
            // the password is not asked again.
            if !matches!(
                e.device_problem(),
                DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. }
            ) {
                let _ = ctx.put_xml(&close_path, "");
            }
            Err(e)
        }
    }
}

/// Opens the speaker of `channel` on a Dahua device. Dahua takes A-law and wants a length
/// up front, so a long one is named.
pub(crate) fn open_dahua(ctx: &DeviceContext, channel: &Channel) -> VmsResult<TalkLine> {
    let path = format!(
        "/cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel={}",
        channel.index
    );
    let headers = [
        ("Content-Type", "Audio/G.711A"),
        ("Content-Length", "9999999"),
    ];
    Ok(TalkLine {
        codec: TalkCodec::G711A,
        wire: Wire::Upload(ctx.open_upload("POST", &path, &headers)?),
        close_path: None,
    })
}

/// Opens the speaker of a camera that takes talk sound on its video port.
pub(crate) fn open_backchannel(ctx: &DeviceContext, channel: &Channel) -> VmsResult<TalkLine> {
    let (line, codec) = crate::backchannel::Line::open(ctx, channel)?;
    Ok(TalkLine {
        codec,
        wire: Wire::Backchannel(line),
        close_path: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hikvision_codec_names() {
        assert_eq!(hikvision_codec("G.711ulaw"), Some(TalkCodec::G711U));
        assert_eq!(hikvision_codec(" G.711alaw "), Some(TalkCodec::G711A));
        assert_eq!(hikvision_codec("G.726"), None);
        assert_eq!(hikvision_codec("AAC"), None);
    }

    #[test]
    fn hikvision_dahua_and_imou_devices_can_be_talked_to() {
        assert!(talk_supported(Vendor::Hikvision));
        assert!(talk_supported(Vendor::Dahua));
        assert!(talk_supported(Vendor::Imou));
        assert!(!talk_supported(Vendor::DahuaEasy4ip));
        assert!(!talk_supported(Vendor::GenericRtsp));
    }
}
