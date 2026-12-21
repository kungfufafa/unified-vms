use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use tiny_http::{Response, ResponseBox};
use vms_application::AppService;
use vms_domain::{ChannelId, ExportId, TimeRange, VmsError};
use vms_storage::ExportState;

use crate::api::{ApiError, content, json_response, with_header};

const MAX_CONCURRENT_EXPORTS: usize = 2;
const RECENT_EXPORTS: usize = 100;

pub(crate) struct Exports {
    dir: PathBuf,
    running: Mutex<usize>,
}

#[derive(Serialize)]
struct ExportFile {
    name: String,
    bytes: u64,
    modified_at: DateTime<Utc>,
    download_url: String,
}

impl Exports {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            running: Mutex::default(),
        }
    }

    pub(crate) fn create(
        &self,
        app: &AppService,
        id: &ChannelId,
        range: TimeRange,
    ) -> Result<ResponseBox, ApiError> {
        if !app.can_on_channel(id, vms_domain::Action::Export) {
            return Err(ApiError::new(
                403,
                "Export access is not available for this channel.",
            ));
        }
        {
            let mut running = self.running.lock();
            if *running >= MAX_CONCURRENT_EXPORTS {
                return Err(ApiError::new(503, "Too many exports are in progress."));
            }
            *running += 1;
        }
        let _permit = Permit(&self.running);
        let job = app.export_recording(id, range, &self.dir, &AtomicBool::new(false))?;
        match job.state {
            ExportState::Completed => {
                let filename = job
                    .output_path
                    .as_deref()
                    .and_then(|path| Path::new(path).file_name())
                    .and_then(|name| name.to_str())
                    .filter(|name| valid_filename(name))
                    .ok_or_else(|| ApiError::new(500, "Export file name is unavailable."))?;
                Ok(json_response(
                    200,
                    json!({
                        "filename": filename, "sha256": job.sha256, "bytes": job.bytes,
                        "download_url": download_url(filename),
                    }),
                ))
            }
            ExportState::Cancelled => Err(ApiError::new(409, "Export was cancelled.")),
            _ => Err(ApiError::new(
                502,
                job.error
                    .as_deref()
                    .map(vms_security::redact_text)
                    .unwrap_or_else(|| "Export failed.".into()),
            )),
        }
    }

    pub(crate) fn list(&self, app: &AppService) -> Result<ResponseBox, ApiError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(json_response(200, Vec::<ExportFile>::new()));
            }
            Err(error) => return Err(storage(error)),
        };
        let mut candidates = Vec::new();
        for entry in entries {
            let entry = entry.map_err(storage)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !valid_filename(&name) || !entry.file_type().map_err(storage)?.is_file() {
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(storage(error)),
            };
            candidates.push(ExportFile {
                download_url: download_url(&name),
                name,
                bytes: metadata.len(),
                modified_at: metadata.modified().map_err(storage)?.into(),
            });
        }
        candidates.sort_unstable_by(|a, b| {
            b.modified_at
                .cmp(&a.modified_at)
                .then_with(|| a.name.cmp(&b.name))
        });
        let mut files = Vec::new();
        for candidate in candidates {
            if self.authorized(app, &candidate.name)? {
                files.push(candidate);
                if files.len() == RECENT_EXPORTS {
                    break;
                }
            }
        }
        Ok(json_response(200, files))
    }

    pub(crate) fn download(
        &self,
        app: &AppService,
        filename: &str,
        inline: bool,
        range_header: Option<&str>,
    ) -> Result<ResponseBox, ApiError> {
        if !valid_filename(filename) {
            return Err(ApiError::invalid("Invalid MP4 export filename."));
        }
        if !self.authorized(app, filename)? {
            return Err(missing());
        }
        let path = self.dir.join(filename);
        let metadata = fs::symlink_metadata(&path).map_err(file_error)?;
        if !metadata.is_file() {
            return Err(missing());
        }
        let total = metadata.len();
        let mut file = File::open(path).map_err(file_error)?;
        let disposition = if inline {
            format!("inline; filename=\"{filename}\"")
        } else {
            format!("attachment; filename=\"{filename}\"")
        };
        if let Some(header) = range_header {
            let Some((start, end)) = parse_byte_range(header, total) else {
                let response = with_header(
                    Response::empty(416),
                    "Content-Range",
                    &format!("bytes */{total}"),
                );
                return Ok(with_header(response, "Accept-Ranges", "bytes").boxed());
            };
            let len = end - start + 1;
            file.seek(SeekFrom::Start(start)).map_err(file_error)?;
            let reader = file.take(len);
            let response = Response::new(
                206.into(),
                Vec::new(),
                reader,
                usize::try_from(len).ok(),
                None,
            );
            let response = content(response, "video/mp4");
            let response = with_header(response, "Accept-Ranges", "bytes");
            let response = with_header(
                response,
                "Content-Range",
                &format!("bytes {start}-{end}/{total}"),
            );
            return Ok(with_header(response, "Content-Disposition", &disposition).boxed());
        }
        let response = content(Response::from_file(file), "video/mp4");
        let response = with_header(response, "Accept-Ranges", "bytes");
        Ok(with_header(response, "Content-Disposition", &disposition).boxed())
    }

    fn authorized(&self, app: &AppService, name: &str) -> Result<bool, ApiError> {
        let id = name
            .strip_suffix(".mp4")
            .and_then(|stem| stem.rsplit_once('_'))
            .and_then(|(_, id)| ExportId::parse(id).ok());
        let Some(id) = id else { return Ok(false) };
        Ok(app
            .downloadable_export(&id)?
            .and_then(|job| job.output_path)
            .is_some_and(|path| Path::new(&path) == self.dir.join(name)))
    }
}

struct Permit<'a>(&'a Mutex<usize>);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.lock() -= 1;
    }
}

pub(crate) fn valid_filename(name: &str) -> bool {
    name.strip_suffix(".mp4")
        .is_some_and(|stem| !stem.is_empty())
        && name.len() <= 255
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end).then_some((start, end))
}

fn download_url(name: &str) -> String {
    format!("/api/exports/{name}")
}

fn missing() -> ApiError {
    ApiError::new(404, "Export file not found.")
}

fn storage(error: io::Error) -> ApiError {
    VmsError::Storage(error.to_string()).into()
}

fn file_error(error: io::Error) -> ApiError {
    if error.kind() == io::ErrorKind::NotFound {
        missing()
    } else {
        storage(error)
    }
}
