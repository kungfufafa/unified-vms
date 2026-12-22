//! Synthetic device simulator (PRD §9 test strategy): RTSP streams that look like a
//! multi-channel recorder, so the media pipeline, reconnect logic and grid can be
//! exercised without real Dahua/Hikvision/EZVIZ hardware. This is not hardware evidence.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::thread::JoinHandle;

pub mod account_service;
pub mod isapi;
mod stream_factory;
pub mod vtm;

use gstreamer as gst;
use gstreamer::glib;

use gstreamer_rtsp_server as rtsp;
use gstreamer_rtsp_server::prelude::*;

const PATTERNS: [&str; 8] = [
    "ball", "smpte", "snow", "circular", "pinwheel", "spokes", "gradient", "colors",
];

#[derive(Debug, Clone)]
pub struct SimConfig {
    /// Loopback by default; the simulator never listens on all interfaces unless asked.
    pub address: String,
    pub port: u16,
    pub cameras: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Digest credentials required when set.
    pub credentials: Option<(String, String)>,
    /// Seconds of video a replay (`/Streaming/tracks/N01`) plays before it ends, like a
    /// recorder's replay at its end time; each replay then starts its own. None: replays are
    /// the endless live main stream.
    pub replay_secs: Option<u32>,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            address: "127.0.0.1".into(),
            port: 8554,
            cameras: 4,
            width: 1280,
            height: 720,
            fps: 25,
            credentials: None,
            replay_secs: None,
        }
    }
}

/// Main and sub stream of channel N are served at `/chN/main` and `/chN/sub`.
pub fn path(channel: u32, sub: bool) -> String {
    format!("/ch{channel}/{}", if sub { "sub" } else { "main" })
}

/// Generic `/chN/main|sub` paths plus Hikvision-style live paths.
fn mount_paths(ch: u32, sub: bool) -> Vec<String> {
    let track = ch * 100 + if sub { 2 } else { 1 };
    vec![path(ch, sub), format!("/Streaming/Channels/{track}")]
}

/// The Hikvision-style replay path of channel N's main stream.
fn replay_path(ch: u32) -> String {
    format!("/Streaming/tracks/{}", ch * 100 + 1)
}

/// The pipeline of a stream; it ends after `frames` frames when given.
fn launch(pattern: &str, w: u32, h: u32, fps: u32, frames: Option<u32>) -> String {
    // H.264 4:2:0 needs even dimensions.
    let (w, h) = (w & !1, h & !1);
    let kbps = (w * h / 900).clamp(256, 4096);
    let frames = frames.map_or(String::new(), |n| format!(" num-buffers={n}"));
    let overlay = if gst::ElementFactory::find("clockoverlay").is_some() {
        "clockoverlay halignment=right valignment=top ! "
    } else {
        ""
    };
    let encoder = if gst::ElementFactory::find("x264enc").is_some() {
        format!("x264enc tune=zerolatency speed-preset=ultrafast bitrate={kbps} key-int-max={fps}")
    } else {
        format!("openh264enc bitrate={} gop-size={fps}", kbps * 1000)
    };
    format!(
        "( videotestsrc is-live=true{frames} pattern={pattern} ! video/x-raw,format=I420,width={w},height={h},framerate={fps}/1 \
         ! {overlay}{encoder} ! rtph264pay name=pay0 pt=96 config-interval=1 )"
    )
}

pub struct SimServer {
    main_loop: glib::MainLoop,
    thread: Option<JoinHandle<()>>,
    pub port: u16,
}

impl SimServer {
    pub fn start(cfg: &SimConfig) -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        let ctx = glib::MainContext::new();
        let server = rtsp::RTSPServer::new();
        server.set_address(&cfg.address);
        server.set_service(&cfg.port.to_string());
        let mounts = server.mount_points().ok_or("no mount points")?;
        let role = "viewer";
        if let Some((user, pass)) = &cfg.credentials {
            let auth = rtsp::RTSPAuth::new();
            let token = rtsp::RTSPToken::builder()
                .field(rtsp::RTSP_TOKEN_MEDIA_FACTORY_ROLE, role)
                .build();
            auth.set_supported_methods(gstreamer_rtsp::RTSPAuthMethod::Digest);
            auth.add_digest(user, pass, &token);
            server.set_auth(Some(&auth));
        }
        // A shared factory serves every client the same running stream (live view); an
        // unshared one starts a stream per client (a replay).
        let factory = |launch: String, shared: bool| {
            let factory = stream_factory::StreamFactory::default();
            factory.set_launch(&launch);
            factory.set_shared(shared);
            if cfg.credentials.is_some() {
                factory.add_role_from_structure(
                    &gst::Structure::builder(role)
                        .field(rtsp::RTSP_PERM_MEDIA_FACTORY_ACCESS, true)
                        .field(rtsp::RTSP_PERM_MEDIA_FACTORY_CONSTRUCT, true)
                        .build(),
                );
            }
            factory
        };
        for ch in 1..=cfg.cameras.max(1) {
            let pattern = PATTERNS[(ch as usize - 1) % PATTERNS.len()];
            for (sub, w, h) in [
                (false, cfg.width, cfg.height),
                (true, cfg.width / 3, cfg.height / 3),
            ] {
                let (w, h) = (w.max(160), h.max(90));
                let live = factory(launch(pattern, w, h, cfg.fps, None), true);
                // GStreamer resolves the mount before the query string. The CGI
                // fixture exposes only camera 1 and uses one feed for both qualities.
                if ch == 1 && !sub {
                    mounts.add_factory("/cam/realmonitor", live.clone());
                }
                for p in mount_paths(ch, sub) {
                    mounts.add_factory(&p, live.clone());
                }
                if !sub {
                    let replay = match cfg.replay_secs {
                        Some(secs) => {
                            let frames = Some(cfg.fps.max(1) * secs.max(1));
                            factory(launch(pattern, w, h, cfg.fps, frames), false)
                        }
                        None => live,
                    };
                    mounts.add_factory(&replay_path(ch), replay);
                }
            }
        }
        server
            .attach(Some(&ctx))
            .map_err(|e| format!("cannot bind RTSP port {}: {e}", cfg.port))?;
        let port = u16::try_from(server.bound_port()).unwrap_or(cfg.port);
        let main_loop = glib::MainLoop::new(Some(&ctx), false);
        let ml = main_loop.clone();
        let thread = std::thread::Builder::new()
            .name("vms-sim".into())
            .spawn(move || {
                let _keep = server;
                if let Ok(_g) = ctx.acquire() {
                    ml.run();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            main_loop,
            thread: Some(thread),
            port,
        })
    }

    pub fn url(&self, channel: u32, sub: bool) -> String {
        format!("rtsp://127.0.0.1:{}{}", self.port, path(channel, sub))
    }
}

impl Drop for SimServer {
    fn drop(&mut self) {
        self.main_loop.quit();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
