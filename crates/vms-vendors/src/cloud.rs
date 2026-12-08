//! Authorized live view via the vendor's regional cloud. Signed playback addresses
//! are resolved when a tile opens and are never part of a saved channel or probe.
use crate::*;
use serde_json::{Value, json};

pub(crate) struct CloudAdapter(pub Vendor);
const LIVE_ONLY: &str = "This cloud connection provides live video only";

fn invalid_response() -> VmsError {
    VmsError::Protocol("The cloud service returned an unexpected response".into())
}

fn api_host(vendor: Vendor, input: &str) -> VmsResult<String> {
    let host = input
        .trim()
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let suffix = match vendor {
        Vendor::EzvizCloud => ".ezvizlife.com",
        Vendor::HikConnect => ".hikcentralconnect.com",
        _ => return Err(invalid_response()),
    };
    if host.strip_suffix(suffix).is_some_and(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }) {
        Ok(host)
    } else {
        Err(VmsError::Validation(format!(
            "Use the regional API domain assigned by {} (ending in {suffix})",
            vendor.label()
        )))
    }
}

struct Cloud<'a> {
    agent: &'a ureq::Agent,
    base: String,
    serial: &'a str,
    token: &'a str,
}

impl<'a> Cloud<'a> {
    fn connect(ctx: &'a DeviceContext) -> VmsResult<Self> {
        vms_domain::validate_device_serial(&ctx.device.host)?;
        let cred = ctx.credential.ok_or_else(|| {
            VmsError::device(DeviceProblem::PasswordMissing, "Enter a cloud access token")
        })?;
        Ok(Self {
            agent: &ctx.http.agent,
            base: format!("https://{}", api_host(ctx.device.vendor, &cred.username)?),
            serial: &ctx.device.host,
            token: cred.password.expose(),
        })
    }

    fn ezviz(&self, path: &str, extra: &[(&str, &str)]) -> VmsResult<Value> {
        let mut form = vec![("accessToken", self.token), ("deviceSerial", self.serial)];
        form.extend_from_slice(extra);
        let response = self
            .agent
            .post(format!("{}/api/lapp/{path}", self.base))
            .send_form(form);
        data(response, "code", "200")
    }

    fn hik(&self, path: &str, body: Value) -> VmsResult<Value> {
        let response = self
            .agent
            .post(format!("{}/api/hccgw/{path}", self.base))
            .header("Token", self.token)
            .content_type("application/json")
            .send(body.to_string().as_str());
        data(response, "errorCode", "0")
    }

    fn hik_channels(&self) -> VmsResult<Vec<(String, ProbedChannel)>> {
        let mut channels = Vec::new();
        let mut fetched = 0;
        for page in 1..=100 {
            let data = self.hik(
                "resource/v1/areas/cameras/get",
                json!({
                    "pageIndex":page, "pageSize":100, "filter":{"deviceSerialNo":self.serial}
                }),
            )?;
            let cameras = data["camera"].as_array().ok_or_else(invalid_response)?;
            for camera in cameras {
                if !camera
                    .pointer("/device/devInfo/serialNo")
                    .and_then(Value::as_str)
                    .is_some_and(|sn| sn.eq_ignore_ascii_case(self.serial))
                {
                    continue;
                }
                let index = number(&camera["device"]["channelInfo"]["no"])?;
                let id = camera["id"]
                    .as_str()
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 64
                            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                    .ok_or_else(invalid_response)?;
                channels.push((id.to_string(), channel(index, &camera["name"])?));
            }
            fetched += cameras.len();
            let total = number(&data["totalCount"]).ok();
            if cameras.is_empty() || total.map_or(cameras.len() < 100, |n| fetched >= n as usize) {
                return Ok(channels);
            }
        }
        Err(VmsError::ResourceLimit(
            "Too many pages of cloud cameras".into(),
        ))
    }

    fn channels(&self, vendor: Vendor) -> VmsResult<Vec<ProbedChannel>> {
        match vendor {
            Vendor::HikConnect => Ok(self
                .hik_channels()?
                .into_iter()
                .map(|(_, channel)| channel)
                .collect()),
            Vendor::EzvizCloud => {
                let data = self.ezviz("device/camera/list", &[])?;
                data.as_array()
                    .ok_or_else(invalid_response)?
                    .iter()
                    .map(|c| channel(number(&c["channelNo"])?, &c["channelName"]))
                    .collect()
            }
            _ => Err(invalid_response()),
        }
    }

    fn address(
        &self,
        vendor: Vendor,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<String> {
        let main = quality == StreamQuality::Main;
        let data;
        let address = match vendor {
            Vendor::EzvizCloud => {
                data = self.ezviz(
                    "live/address/get",
                    &[
                        ("channelNo", &channel.index.to_string()),
                        ("protocol", "2"),
                        ("quality", if main { "1" } else { "2" }),
                    ],
                )?;
                data["url"].as_str()
            }
            Vendor::HikConnect => {
                let (id, _) = self
                    .hik_channels()?
                    .into_iter()
                    .find(|(_, camera)| camera.index == channel.index)
                    .ok_or_else(|| {
                        VmsError::device(
                            DeviceProblem::StreamNotFound,
                            "Channel no longer available on Hik-Connect Team",
                        )
                    })?;
                data = self.hik("video/v1/live/address/get", json!({"deviceSerial":self.serial,"resourceId":id,"type":"1","protocol":2,"quality":if main {1} else {2}}))?;
                data["url"].as_str().or_else(|| data["playUrl"].as_str())
            }
            _ => return Err(invalid_response()),
        };
        let address = address.filter(|uri| {
            uri.parse::<ureq::http::Uri>().ok().is_some_and(|u| u.scheme_str()==Some("https") && u.authority().is_some_and(|a| !a.as_str().contains('@')))
        }).ok_or_else(|| VmsError::device(DeviceProblem::StreamNotFound,"No HTTPS live address available for this channel. Check that cloud live streaming is enabled."))?;
        Ok(address.to_string())
    }
}

fn number(v: &Value) -> VmsResult<u32> {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| v.as_str()?.parse().ok())
        .ok_or_else(invalid_response)
}

fn channel(index: u32, name: &Value) -> VmsResult<ProbedChannel> {
    if index == 0 {
        return Err(invalid_response());
    }
    let name = name
        .as_str()
        .and_then(crate::probe::clean_reported)
        .unwrap_or_else(|| format!("Camera {index}"));
    Ok(ProbedChannel::new(index, name))
}

fn data(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    code_key: &str,
    success: &str,
) -> VmsResult<Value> {
    let mut response = response.map_err(|_| {
        VmsError::device(
            DeviceProblem::Unreachable,
            "Could not reach the regional cloud API over HTTPS",
        )
    })?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let problem = if matches!(status, 401 | 403) {
            DeviceProblem::AccessDenied
        } else {
            DeviceProblem::ApiUnavailable
        };
        return Err(VmsError::device(
            problem,
            format!("Cloud API returned HTTP {status}"),
        ));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .map_err(|_| invalid_response())?;
    let mut envelope: Value = serde_json::from_slice(&body).map_err(|_| invalid_response())?;
    let code = envelope
        .pointer(&format!("/{code_key}"))
        .ok_or_else(invalid_response)?;
    let code = code
        .as_str()
        .map(str::to_owned)
        .or_else(|| code.as_i64().map(|n| n.to_string()))
        .ok_or_else(invalid_response)?;
    if code != success {
        let code =
            if code.len() <= 24 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                &code
            } else {
                "unknown"
            };
        return Err(VmsError::device(
            DeviceProblem::Other,
            format!(
                "Cloud request declined ({code}). Check the token, device permissions and cloud live service."
            ),
        ));
    }
    let payload = if code_key == "result/code" {
        "/result/data"
    } else {
        "/data"
    };
    envelope
        .pointer_mut(payload)
        .map(Value::take)
        .ok_or_else(invalid_response)
}

impl VendorAdapter for CloudAdapter {
    fn vendor(&self) -> Vendor {
        self.0
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let cloud = Cloud::connect(ctx)?;
        let channels = cloud.channels(self.0)?;
        if channels.is_empty() {
            return Err(VmsError::device(
                DeviceProblem::AccessDenied,
                "No authorized channels for this serial number",
            ));
        }
        let now = Utc::now();
        let mut result = ProbeResult::new(
            if channels.len() == 1 {
                DeviceKind::IpCamera
            } else {
                DeviceKind::Nvr
            },
            now,
        );
        result.serial = Some(cloud.serial.into());
        result.channels = channels;
        result.capabilities = CapabilitySet::new(
            CapabilityKind::ALL
                .into_iter()
                .map(|kind| {
                    let (status, detail) = match kind {
                        CapabilityKind::LiveView => (
                            CapabilityStatus::Partial,
                            "Cloud channels found. Live access is checked when the camera opens",
                        ),
                        CapabilityKind::SubStream => (
                            CapabilityStatus::Unknown,
                            "Depends on the cloud stream available",
                        ),
                        _ => (CapabilityStatus::Unsupported, LIVE_ONLY),
                    };
                    CapabilityRecord::new(kind, status, detail, now)
                })
                .collect(),
        );
        Ok(result)
    }

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let uri = Cloud::connect(ctx)?.address(self.0, channel, quality)?;
        Ok(StreamDescriptor::new(uri, None, quality))
    }
    fn search_recordings(
        &self,
        _: &DeviceContext,
        _: &Channel,
        _: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        Err(VmsError::unsupported(
            CapabilityKind::RecordingSearch,
            LIVE_ONLY,
        ))
    }
    fn playback_stream(
        &self,
        _: &DeviceContext,
        _: &Channel,
        _: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        Err(VmsError::unsupported(CapabilityKind::Replay, LIVE_ONLY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tiny_http::{Response, Server};

    #[test]
    fn token_destinations_are_scoped_to_the_chosen_platform() {
        assert_eq!(
            api_host(
                Vendor::HikConnect,
                "https://isgp-team.hikcentralconnect.com/"
            )
            .unwrap(),
            "isgp-team.hikcentralconnect.com"
        );
        for invalid in [
            "evil.test",
            "isgpopen.ezvizlife.com.evil.test",
            "evil.test/?isgpopen.ezvizlife.com",
            "user@isgpopen.ezvizlife.com",
            "openapi-sg.easy4ip.com",
        ] {
            assert!(api_host(Vendor::EzvizCloud, invalid).is_err());
        }
    }

    #[test]
    fn each_service_discovers_the_recorder_channel_and_resolves_its_live_address() {
        const URL: &str = "https://media.example/opaque.m3u8?t=private";
        for vendor in [Vendor::HikConnect, Vendor::EzvizCloud] {
            let server = Server::http("127.0.0.1:0").unwrap();
            let base = format!("http://{}", server.server_addr());
            let worker = std::thread::spawn(move || {
                let count = if vendor == Vendor::HikConnect { 3 } else { 2 };
                for _ in 0..count {
                    let mut request = server
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap()
                        .expect("cloud request");
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let response = match (vendor, request.url()) {
                        (Vendor::EzvizCloud, path) => {
                            assert!(
                                body.contains("accessToken=token")
                                    && body.contains("deviceSerial=CAM123")
                            );
                            if path.ends_with("/device/camera/list") {
                                json!({"code":"200","data":[{"channelNo":2,"channelName":"Gate"}]})
                            } else {
                                assert_eq!(path, "/api/lapp/live/address/get");
                                assert!(
                                    body.contains("channelNo=2") && body.contains("protocol=2")
                                );
                                json!({"code":"200","data":{"url":URL}})
                            }
                        }
                        (Vendor::HikConnect, path) => {
                            assert!(
                                request
                                    .headers()
                                    .iter()
                                    .any(|h| h.field.equiv("Token") && h.value.as_str() == "token")
                            );
                            let b: Value = serde_json::from_str(&body).unwrap();
                            if path.ends_with("/areas/cameras/get") {
                                assert_eq!(b["filter"]["deviceSerialNo"], "CAM123");
                                json!({"errorCode":"0","data":{"totalCount":1,"camera":[{"id":"resource2","name":"Gate","device":{"devInfo":{"serialNo":"CAM123"},"channelInfo":{"no":"2"}}}]}})
                            } else {
                                assert_eq!(path, "/api/hccgw/video/v1/live/address/get");
                                assert_eq!(b["resourceId"], "resource2");
                                assert_eq!(b["protocol"], 2);
                                json!({"errorCode":"0","data":{"url":URL}})
                            }
                        }
                        _ => unreachable!(),
                    };
                    request
                        .respond(Response::from_string(response.to_string()))
                        .unwrap();
                }
            });
            let http = HttpClient::default();
            let cloud = Cloud {
                agent: &http.agent,
                base,
                serial: "CAM123",
                token: "token",
            };
            let channels = cloud.channels(vendor).unwrap();
            assert_eq!(channels.len(), 1);
            assert_eq!((channels[0].index, channels[0].name.as_str()), (2, "Gate"));
            let camera = Channel::new(DeviceId::new(), 2, "Gate").unwrap();
            let uri = cloud.address(vendor, &camera, StreamQuality::Sub).unwrap();
            assert_eq!(uri, URL);
            assert!(
                !format!("{:?}", StreamDescriptor::new(uri, None, StreamQuality::Sub))
                    .contains("private")
            );
            worker.join().unwrap();
        }
    }
}
