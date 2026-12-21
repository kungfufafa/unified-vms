use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use tiny_http::{Method, Request, Response, ResponseBox};
use uuid::Uuid;
use vms_application::{ImportOptions, MAX_SETUP_FILE_BYTES, OpenedSetup, SecretString};
use vms_domain::{
    AccessTarget, Action, ChannelId, GridSize, LayoutId, SavedLayout, SiteId, UserId, VmsError,
};
use vms_storage::{AuditCategory, AuditFilter, format_audit_csv};

use crate::api::{
    ApiError, Result, content, json_body, json_response, limited_json_body, parameter, with_header,
};
use crate::auth::SessionInfo;

const AUDIT_ROWS: usize = 300;
const MAX_UPLOAD: u64 = MAX_SETUP_FILE_BYTES.div_ceil(3) as u64 * 4 + 16 * 1024;

pub(crate) struct SetupTicket {
    id: Uuid,
    opened: OpenedSetup,
    expires: Instant,
}

impl SetupTicket {
    pub(crate) fn expired(&self) -> bool {
        Instant::now() >= self.expires
    }
}

#[derive(Deserialize)]
struct SetupUpload {
    file: String,
    #[serde(deserialize_with = "secret")]
    passphrase: SecretString,
}

fn secret<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<SecretString, D::Error> {
    String::deserialize(input).map(SecretString::new)
}

#[derive(Deserialize)]
struct SetupApply {
    ticket: Uuid,
    #[serde(default)]
    import_users: bool,
    #[serde(default)]
    merge_sites_by_name: bool,
    #[serde(default)]
    replace_saved_passwords: bool,
}

#[derive(Deserialize)]
struct NewLayout {
    name: String,
    site_id: Option<SiteId>,
    grid: GridSize,
    owner: Option<UserId>,
    slots: Vec<Option<ChannelId>>,
}

pub(crate) fn route(
    session: &SessionInfo,
    request: &mut Request,
    method: &Method,
    path: &str,
    query: &str,
) -> Option<Result<ResponseBox>> {
    let app = &session.app;
    let response = (|| {
        match (method, path) {
            (Method::Get, "/api/audit" | "/api/audit/csv") => {
                let entries = app.audit_events(AUDIT_ROWS)?;
                let filter = audit_filter(query)?;
                let rows: Vec<_> = entries
                    .iter()
                    .filter(|event| filter.matches(event))
                    .collect();
                if path.ends_with("/csv") {
                    let filename =
                        format!("audit-{}.csv", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
                    Ok(with_header(
                        content(
                            Response::from_string(format_audit_csv(&rows)),
                            "text/csv; charset=utf-8",
                        ),
                        "Content-Disposition",
                        &format!("attachment; filename=\"{filename}\""),
                    )
                    .boxed())
                } else {
                    Ok(json_response(200, rows))
                }
            }
            (Method::Post, "/api/audit/verify") => {
                let verified = app.verify_audit_chain().map_err(|error| match error {
                    VmsError::Storage(message)
                        if message.starts_with("audit chain broken at event ") =>
                    {
                        ApiError::new(409, message)
                    }
                    error => error.into(),
                })?;
                Ok(json_response(200, json!({ "verified": verified })))
            }
            (Method::Get, "/api/layouts") => Ok(json_response(200, app.layouts()?)),
            (Method::Post, "/api/layouts") => {
                let input: NewLayout = json_body(request)?;
                let mut layout = SavedLayout::new(input.name, input.site_id, input.grid)?;
                if input.slots.len() != layout.slots().len() {
                    return Err(ApiError::invalid("Supply one slot per tile."));
                }
                layout.owner = input.owner;
                for (index, slot) in input.slots.into_iter().enumerate() {
                    layout.set_slot(index, slot)?;
                }
                app.save_layout(&layout)?;
                Ok(json_response(201, layout))
            }
            (Method::Post, "/api/setup/open") => {
                require_setup(session)?;
                let mut pending = session.setup.try_lock().ok_or_else(|| {
                    ApiError::new(409, "Another setup file operation is in progress.")
                })?;
                let input: SetupUpload = limited_json_body(request, MAX_UPLOAD)?;
                let bytes = STANDARD
                    .decode(input.file)
                    .map_err(|_| ApiError::invalid("Invalid setup file encoding."))?;
                if bytes.len() > MAX_SETUP_FILE_BYTES {
                    return Err(ApiError::new(413, "Setup file is too large."));
                }
                let opened = app.open_setup(&bytes, input.passphrase.expose())?;
                if !session.fresh() {
                    return Err(VmsError::Unauthenticated.into());
                }
                let id = Uuid::new_v4();
                let response = json_response(
                    200,
                    json!({
                        "ticket": id, "summary": opened.summary(), "preview": opened.preview(),
                    }),
                );
                *pending = Some(SetupTicket {
                    id,
                    opened,
                    expires: Instant::now() + Duration::from_secs(15 * 60),
                });
                Ok(response)
            }
            (Method::Post, "/api/setup/status") => {
                require_setup(session)?;
                app.secrets_ok()?;
                Ok(Response::empty(204).boxed())
            }
            (Method::Post, "/api/setup/import") => {
                require_setup(session)?;
                let input: SetupApply = json_body(request)?;
                let mut pending = session.setup.try_lock().ok_or_else(|| {
                    ApiError::new(409, "Another setup file operation is in progress.")
                })?;
                let ticket = pending
                    .as_ref()
                    .filter(|t| t.id == input.ticket && !t.expired())
                    .ok_or_else(|| {
                        ApiError::new(409, "The setup preview expired; open the file again.")
                    })?;
                let report = app.import_setup(
                    &ticket.opened,
                    &ImportOptions {
                        import_users: input.import_users,
                        merge_sites_by_name: input.merge_sites_by_name,
                        replace_saved_passwords: input.replace_saved_passwords,
                        admin_proof: None,
                    },
                )?;
                pending.take();
                Ok(json_response(200, report))
            }
            (Method::Delete, "/api/setup/open") => {
                require_setup(session)?;
                let input: SetupApply = json_body(request)?;
                if let Some(mut pending) = session.setup.try_lock()
                    && pending
                        .as_ref()
                        .is_some_and(|ticket| ticket.id == input.ticket)
                {
                    pending.take();
                }
                Ok(Response::empty(204).boxed())
            }
            (Method::Post, "/api/devices/discover") => Ok(json_response(
                200,
                app.discover_devices(Duration::from_secs(3))?,
            )),
            (Method::Get | Method::Put | Method::Delete, _)
                if path.starts_with("/api/layouts/") =>
            {
                let id = LayoutId::parse(&path["/api/layouts/".len()..])?;
                match *method {
                    Method::Put => {
                        let layout: SavedLayout = json_body(request)?;
                        if layout.id != id {
                            return Err(ApiError::invalid(
                                "Layout ID does not match the request path.",
                            ));
                        }
                        if !app.layouts()?.iter().any(|existing| existing.id == id) {
                            return Err(ApiError::new(404, "Layout not found."));
                        }
                        app.save_layout(&layout)?;
                        Ok(json_response(200, layout))
                    }
                    Method::Delete => {
                        app.delete_layout(&id)?;
                        Ok(Response::empty(204).boxed())
                    }
                    _ => {
                        let layout = app
                            .layouts()?
                            .into_iter()
                            .find(|layout| layout.id == id)
                            .ok_or_else(|| ApiError::new(404, "Layout not found."))?;
                        Ok(json_response(200, layout))
                    }
                }
            }
            _ => return Ok(None),
        }
        .map(Some)
    })();
    response.transpose()
}

fn require_setup(session: &SessionInfo) -> Result<()> {
    session
        .app
        .authorize(Action::ManageDevice, &AccessTarget::global())?;
    Ok(())
}

fn audit_filter(query: &str) -> Result<AuditFilter> {
    let category = match parameter(query, "category") {
        None | Some("all") => AuditCategory::All,
        Some("sign_in") => AuditCategory::SignIn,
        Some("device") => AuditCategory::Device,
        Some("video") => AuditCategory::Video,
        Some("users") => AuditCategory::Users,
        _ => return Err(ApiError::invalid("Unknown audit category.")),
    };
    let failed_only = match parameter(query, "failed_only") {
        None | Some("false") => false,
        Some("true") => true,
        _ => return Err(ApiError::invalid("Invalid failed-only filter.")),
    };
    let q = parameter(query, "q").unwrap_or("");
    if q.len() > 4096 {
        return Err(ApiError::invalid("Audit search is too long."));
    }
    let mut bytes = q.bytes();
    let mut text = Vec::with_capacity(q.len());
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => text.push(b' '),
            b'%' => {
                let digit = |b: u8| char::from(b).to_digit(16);
                let (Some(hi), Some(lo)) =
                    (bytes.next().and_then(digit), bytes.next().and_then(digit))
                else {
                    return Err(ApiError::invalid("Invalid audit search encoding."));
                };
                text.push((hi * 16 + lo) as u8);
            }
            _ => text.push(byte),
        }
    }
    let text =
        String::from_utf8(text).map_err(|_| ApiError::invalid("Invalid audit search encoding."))?;
    Ok(AuditFilter::new(category, failed_only, &text))
}
