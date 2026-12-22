use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use uuid::Uuid;
use vms_application::easy_connect::{BRANDS, CheckedDevice, connection_options};

use super::*;
use crate::{auth::SessionInfo, streams};

const MAX_DRAFTS: usize = 32;
/// How long a cancel that overtook its test keeps waiting for it.
const OVERTAKEN_FOR: Duration = Duration::from_secs(60);

/// A session's connection tests, from the start of the device check until the draft is
/// saved, cancelled or expires. The device is never contacted under the lock.
#[derive(Default)]
pub(crate) struct Drafts {
    state: Mutex<State>,
    preview: Mutex<()>,
}

#[derive(Default)]
struct State {
    /// Keyed by ticket, which the client learns only from a successful check.
    tests: HashMap<Uuid, Test>,
    /// Attempts cancelled before their test arrived, oldest first.
    overtaken: VecDeque<(Uuid, Instant)>,
}

struct Test {
    attempt: Option<Uuid>,
    stage: Stage,
}

enum Stage {
    Checking(Arc<AtomicBool>),
    Ready(Arc<Draft>),
}

impl Test {
    fn end(self) {
        match self.stage {
            Stage::Checking(stop) => stop.store(true, Ordering::Release),
            Stage::Ready(draft) => draft.cancelled.store(true, Ordering::Release),
        }
    }
}

struct Draft {
    checked: CheckedDevice,
    cancelled: AtomicBool,
    has_picture: Mutex<bool>,
}

impl Drafts {
    pub(crate) fn clear(&self) {
        let mut state = self.state.lock();
        state.tests.drain().for_each(|(_, test)| test.end());
        state.overtaken.clear();
    }

    pub(crate) fn reap(&self) {
        let mut state = self.state.lock();
        state.tests.retain(|_, test| match &test.stage {
            Stage::Ready(draft) if draft.checked.expired() => {
                draft.cancelled.store(true, Ordering::Release);
                false
            }
            _ => true,
        });
        state
            .overtaken
            .retain(|(_, cancelled)| cancelled.elapsed() < OVERTAKEN_FOR);
    }

    fn get(&self, ticket: Uuid) -> Result<Arc<Draft>> {
        match self.state.lock().tests.get(&ticket) {
            Some(Test {
                stage: Stage::Ready(draft),
                ..
            }) => Ok(draft.clone()),
            _ => Err(ApiError::new(
                410,
                "Connection check expired. Test the device again.",
            )),
        }
    }

    fn discard(&self, ticket: Uuid) {
        let test = self.state.lock().tests.remove(&ticket);
        if let Some(test) = test {
            test.end();
        }
    }

    /// Cancels a test by the attempt its client named: while the device is checked, after
    /// a success the client never read, or before the test arrives.
    fn cancel(&self, attempt: Uuid) {
        let mut state = self.state.lock();
        let State { tests, overtaken } = &mut *state;
        match tests
            .iter_mut()
            .find(|(_, test)| test.attempt == Some(attempt))
        {
            Some((
                _,
                Test {
                    stage: Stage::Checking(stop),
                    ..
                },
            )) => stop.store(true, Ordering::Release),
            Some((&ticket, _)) => {
                let test = tests.remove(&ticket);
                drop(state);
                if let Some(test) = test {
                    test.end();
                }
            }
            None if overtaken.iter().any(|(id, _)| *id == attempt) => {}
            None => {
                if overtaken.len() >= MAX_DRAFTS {
                    overtaken.pop_front();
                }
                overtaken.push_back((attempt, Instant::now()));
            }
        }
    }

    /// Holds a place for a test before the device is contacted.
    fn reserve(&self, session: &SessionInfo, attempt: Option<Uuid>) -> Result<Reservation<'_>> {
        let mut state = self.state.lock();
        if !session.fresh() {
            return Err(VmsError::Unauthenticated.into());
        }
        if let Some(attempt) = attempt {
            if let Some(at) = state.overtaken.iter().position(|(id, _)| *id == attempt) {
                state.overtaken.remove(at);
                return Err(cancelled());
            }
            if state
                .tests
                .values()
                .any(|test| test.attempt == Some(attempt))
            {
                return Err(ApiError::new(409, "This connection test already ran."));
            }
        }
        if state.tests.len() >= MAX_DRAFTS {
            return Err(ApiError::new(
                409,
                "Finish or cancel another connection first.",
            ));
        }
        let ticket = Uuid::new_v4();
        let stop = Arc::new(AtomicBool::new(false));
        state.tests.insert(
            ticket,
            Test {
                attempt,
                stage: Stage::Checking(stop.clone()),
            },
        );
        Ok(Reservation {
            drafts: self,
            ticket,
            stop,
        })
    }
}

fn cancelled() -> ApiError {
    ApiError::new(409, "This connection test was cancelled.")
}

/// A test whose device check is running. Dropped unfinished, it gives its place back.
struct Reservation<'a> {
    drafts: &'a Drafts,
    ticket: Uuid,
    stop: Arc<AtomicBool>,
}

impl Reservation<'_> {
    /// Makes the checked device a draft, unless the test was cancelled or the session
    /// ended meanwhile.
    fn complete(self, session: &SessionInfo, checked: CheckedDevice) -> Result<Uuid> {
        let mut state = self.drafts.state.lock();
        if !session.fresh() {
            return Err(VmsError::Unauthenticated.into());
        }
        let Some(test) = state.tests.get_mut(&self.ticket) else {
            return Err(cancelled());
        };
        if self.stop.load(Ordering::Acquire) {
            return Err(cancelled());
        }
        test.stage = Stage::Ready(Arc::new(Draft {
            checked,
            cancelled: AtomicBool::new(false),
            has_picture: Mutex::new(false),
        }));
        Ok(self.ticket)
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut state = self.drafts.state.lock();
        if let Some(Test {
            stage: Stage::Checking(_),
            ..
        }) = state.tests.get(&self.ticket)
        {
            state.tests.remove(&self.ticket);
        }
    }
}

#[derive(Deserialize)]
struct TestInput {
    /// Chosen by the client for each test, so it can cancel before it has the ticket.
    attempt_id: Option<Uuid>,
    #[serde(flatten)]
    device: DeviceInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    ticket: String,
    index: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    ticket: String,
    #[serde(default)]
    inventory_only: bool,
    name: Option<String>,
    site_id: Option<SiteId>,
    new_site: Option<Site>,
}

#[derive(Deserialize)]
struct Cancel {
    ticket: Option<String>,
    attempt_id: Option<Uuid>,
}

fn parse(ticket: &str) -> Result<Uuid> {
    Uuid::parse_str(ticket).map_err(|_| ApiError::invalid("Invalid connection ticket."))
}

pub(super) fn route(
    pool: &streams::Pool,
    session: &SessionInfo,
    request: &mut Request,
    method: &Method,
    path: &str,
) -> Result<ResponseBox> {
    let app = &session.app;
    app.authorize(Action::ManageDevice, &AccessTarget::global())?;
    let drafts = &session.connections;
    drafts.reap();
    match (method, path) {
        (Method::Post, "/api/connections/accounts") => {
            let action = limited_json_body(request, 512 * 1024)?;
            let panel = app.account_panel(action)?;
            if !session.fresh() {
                return Err(VmsError::Unauthenticated.into());
            }
            Ok(json_response(200, panel))
        }
        (Method::Get, "/api/connections/options") => {
            Ok(json_response(200, BRANDS.map(connection_options)))
        }
        (Method::Post, "/api/connections/test") => {
            let TestInput {
                attempt_id,
                device: input,
            } = json_body(request)?;
            if input.new_site.is_some() {
                return Err(ApiError::invalid("Choose the new site when saving."));
            }
            let (device, credential, paths) = input.build()?;
            let reservation = drafts.reserve(session, attempt_id)?;
            let checked = app.check_connection(
                device,
                credential,
                paths
                    .as_ref()
                    .map(|(main, sub)| (main.as_str(), sub.as_deref())),
                reservation.stop.clone(),
            )?;
            let mut response = probe_view(checked.probe());
            response["duplicate"] = json!(checked.duplicate(app)?);
            let ticket = reservation.complete(session, checked)?;
            response["ticket"] = json!(ticket.to_string());
            Ok(json_response(200, response))
        }
        (Method::Post, "/api/connections/preview") => {
            let input: Preview = json_body(request)?;
            let id = parse(&input.ticket)?;
            let draft = drafts.get(id)?;
            let _slot = drafts
                .preview
                .try_lock()
                .ok_or_else(|| ApiError::new(409, "Wait for the current preview to finish."))?;
            let _capacity = pool.claim_playback(true)?;
            let mut has_picture = draft
                .has_picture
                .try_lock()
                .ok_or_else(|| ApiError::new(409, "Already saving this device."))?;
            *has_picture = false;
            let frame = draft
                .checked
                .preview(app, input.index, &draft.cancelled)
                .inspect_err(|error| {
                    if matches!(
                        error.device_problem(),
                        DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. }
                    ) {
                        drafts.discard(id);
                    }
                })?;
            let jpeg = streams::encode(&frame)
                .ok_or_else(|| ApiError::new(502, "Cannot decode the preview frame."))?;
            if !session.fresh() || draft.cancelled.load(Ordering::Acquire) {
                return Err(VmsError::Cancelled.into());
            }
            *has_picture = true;
            Ok(content(Response::from_data(jpeg), "image/jpeg").boxed())
        }
        (Method::Post, "/api/connections/save") => {
            let input: Save = json_body(request)?;
            let id = parse(&input.ticket)?;
            let draft = drafts.get(id)?;
            let has_picture = draft
                .has_picture
                .try_lock()
                .ok_or_else(|| ApiError::new(409, "Wait for the preview or save to finish."))?;
            if !session.fresh() || draft.cancelled.load(Ordering::Acquire) {
                return Err(VmsError::Cancelled.into());
            }
            if !*has_picture && !input.inventory_only {
                return Err(ApiError::invalid(
                    "Preview a channel or confirm saving without video.",
                ));
            }
            let (device, channels) =
                draft
                    .checked
                    .save(app, input.site_id, input.name, input.new_site.as_ref())?;
            drafts.discard(id);
            Ok(json_response(
                201,
                json!({ "device": device_view(&device, &channels), "record": device, "channels": channels }),
            ))
        }
        (Method::Post, "/api/connections/cancel") => {
            let input: Cancel = json_body(request)?;
            if input.ticket.is_none() && input.attempt_id.is_none() {
                return Err(ApiError::invalid("Name the connection test to cancel."));
            }
            if let Some(ticket) = input.ticket {
                drafts.discard(parse(&ticket)?);
            }
            if let Some(attempt) = input.attempt_id {
                drafts.cancel(attempt);
            }
            Ok(Response::empty(204).boxed())
        }
        _ => Err(ApiError::new(404, "Not found.")),
    }
}
