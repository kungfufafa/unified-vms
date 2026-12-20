use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::json;
use tiny_http::{Request, Response, ResponseBox};
use vms_application::TALK_LIMIT;
use vms_domain::{Action, ChannelId, TalkCodec};

use crate::api::{ApiError, json_response};
use crate::auth::{SessionInfo, header};

const MAX_CHUNK: usize = 1_600;

#[derive(Default)]
pub(crate) struct Manager(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    active: Option<Arc<Talk>>,
    pending: Option<(Arc<Talk>, Receiver<Vec<u8>>)>,
    running: bool,
}

struct Talk {
    owner: Weak<SessionInfo>,
    channel: ChannelId,
    stop: AtomicBool,
    started_at: Instant,
    codec: Mutex<Option<TalkCodec>>,
    audio: SyncSender<Vec<u8>>,
}

impl Talk {
    fn owned_by(&self, session: &Arc<SessionInfo>) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(session))
    }

    fn live(&self) -> bool {
        !self.stop.load(Ordering::Acquire) && self.started_at.elapsed() < TALK_LIMIT
    }

    fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Manager {
    pub(crate) fn status(&self, session: &Arc<SessionInfo>) -> ResponseBox {
        let active = self.0.lock().active.clone();
        let visible = active.filter(|talk| {
            talk.owned_by(session)
                && talk.live()
                && session.app.can_on_channel(&talk.channel, Action::ViewLive)
        });
        match visible {
            Some(talk) => {
                let codec = talk.codec.lock().map(|codec| match codec {
                    TalkCodec::G711U => "pcmu",
                    TalkCodec::G711A => "pcma",
                });
                json_response(
                    200,
                    json!({"active": true, "channel_id": talk.channel, "codec": codec}),
                )
            }
            None => json_response(200, json!({"active": false, "channel_id": null})),
        }
    }

    pub(crate) fn start(
        &self,
        session: &Arc<SessionInfo>,
        channel: ChannelId,
    ) -> Result<ResponseBox, ApiError> {
        if !session.app.can_talk(&channel)? {
            return Err(ApiError::invalid("Talk is not supported for this channel."));
        }
        let mut state = self.0.lock();
        if let Some(old) = state.active.take() {
            old.cancel();
        }
        if !state.running {
            let shared = self.0.clone();
            thread::Builder::new()
                .spawn(move || worker(&shared))
                .map_err(|error| {
                    tracing::warn!(%error, "could not spawn talk worker");
                    ApiError::new(503, "Could not start talk.")
                })?;
            state.running = true;
        }
        let (send, receive) = mpsc::sync_channel(2);
        let talk = Arc::new(Talk {
            owner: Arc::downgrade(session),
            channel,
            stop: AtomicBool::new(false),
            started_at: Instant::now(),
            codec: Mutex::new(None),
            audio: send,
        });
        let response = json_response(200, json!({"active": true, "channel_id": talk.channel}));
        state.pending = Some((talk.clone(), receive));
        state.active = Some(talk);
        Ok(response)
    }

    pub(crate) fn stop(&self, session: &Arc<SessionInfo>, channel: &ChannelId) -> ResponseBox {
        let mut state = self.0.lock();
        if let Some(talk) = &state.active
            && talk.owned_by(session)
            && &talk.channel == channel
        {
            talk.cancel();
            state.active = None;
            state.pending = None;
        }
        json_response(200, json!({"active": false}))
    }

    pub(crate) fn audio(
        &self,
        request: &mut Request,
        session: &Arc<SessionInfo>,
        channel: &ChannelId,
    ) -> Result<ResponseBox, ApiError> {
        if header(request, "Content-Type") != Some("application/octet-stream") {
            return Err(ApiError::new(415, "Expected application/octet-stream."));
        }
        let active = self.0.lock().active.clone();
        let talk = active
            .filter(|talk| {
                talk.owned_by(session)
                    && &talk.channel == channel
                    && talk.live()
                    && talk.codec.lock().is_some()
            })
            .ok_or_else(|| ApiError::new(409, "No ready talk session for this channel."))?;
        let mut audio = Vec::new();
        request
            .as_reader()
            .take(MAX_CHUNK as u64 + 1)
            .read_to_end(&mut audio)
            .map_err(|_| ApiError::invalid("Could not read audio."))?;
        if audio.len() > MAX_CHUNK {
            return Err(ApiError::new(413, "Audio chunk is too large."));
        }
        if audio.is_empty() {
            return Err(ApiError::invalid("Audio chunk is empty."));
        }
        match talk.audio.try_send(audio) {
            Ok(()) => Ok(Response::empty(204).boxed()),
            Err(TrySendError::Full(_)) => Err(ApiError::new(
                429,
                "Audio queue is full; discard this chunk.",
            )),
            Err(TrySendError::Disconnected(_)) => Err(ApiError::new(409, "Talk has stopped.")),
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        if let Some(talk) = state.active.take() {
            talk.cancel();
        }
        state.pending = None;
    }
}

fn worker(shared: &Mutex<State>) {
    loop {
        let (talk, audio) = {
            let mut state = shared.lock();
            let Some(pending) = state.pending.take() else {
                state.running = false;
                return;
            };
            pending
        };
        if let Some(session) = talk.owner.upgrade()
            && talk.live()
            && session.fresh()
        {
            let app = session.app.clone();
            drop(session);
            let result = app.talk_with_source(&talk.channel, &talk.stop, |codec| {
                *talk.codec.lock() = Some(codec);
                Ok(|| {
                    if !talk.live()
                        || !talk.owner.upgrade().is_some_and(|session| session.fresh())
                        || app.current_user().is_none()
                    {
                        talk.cancel();
                        return Ok(None);
                    }
                    Ok(audio.recv_timeout(Duration::from_millis(100)).ok())
                })
            });
            if let Err(error) = result {
                tracing::debug!(error = %vms_security::redact_text(&error.to_string()), "talk ended");
            }
        }
        talk.cancel();
        let mut state = shared.lock();
        if state
            .active
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &talk))
        {
            state.active = None;
        }
    }
}
