use crate::{Database, bad_value, db_err, parse_ts, ts};
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row, params};
use vms_domain::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl ExportState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Queued,
            Self::Running,
            Self::Completed,
            Self::Failed,
            Self::Cancelled,
        ]
        .into_iter()
        .find(|x| x.as_str() == s)
    }

    pub fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportJob {
    pub id: ExportId,
    pub channel_id: ChannelId,
    pub requested_by: Option<UserId>,
    pub range: TimeRange,
    pub state: ExportState,
    pub output_path: Option<String>,
    pub sha256: Option<String>,
    pub bytes: Option<u64>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl ExportJob {
    pub fn new(channel_id: ChannelId, requested_by: Option<UserId>, range: TimeRange) -> Self {
        Self {
            id: ExportId::new(),
            channel_id,
            requested_by,
            range,
            state: ExportState::Queued,
            output_path: None,
            sha256: None,
            bytes: None,
            error: None,
            created_at: Utc::now(),
            finished_at: None,
        }
    }
}

fn job_row(r: &Row) -> rusqlite::Result<ExportJob> {
    let state: String = r.get(5)?;
    let start = parse_ts(&r.get::<_, String>(3)?)?;
    let end = parse_ts(&r.get::<_, String>(4)?)?;
    Ok(ExportJob {
        id: ExportId::from_raw(r.get::<_, String>(0)?),
        channel_id: ChannelId::from_raw(r.get::<_, String>(1)?),
        requested_by: r.get::<_, Option<String>>(2)?.map(UserId::from_raw),
        range: TimeRange::new(start, end).map_err(|_| bad_value("range", "inverted"))?,
        state: ExportState::parse(&state).ok_or_else(|| bad_value("export state", &state))?,
        output_path: r.get(6)?,
        sha256: r.get(7)?,
        bytes: r.get::<_, Option<i64>>(8)?.map(|b| b as u64),
        error: r.get(9)?,
        created_at: parse_ts(&r.get::<_, String>(10)?)?,
        finished_at: r
            .get::<_, Option<String>>(11)?
            .map(|s| parse_ts(&s))
            .transpose()?,
    })
}

const JOB_COLS: &str = "id, channel_id, requested_by, range_start, range_end, state, \
     output_path, sha256, bytes, error, created_at, finished_at";

impl Database {
    pub fn save_export_job(&self, j: &ExportJob) -> VmsResult<()> {
        let sql = format!(
            "INSERT INTO export_jobs ({JOB_COLS}) VALUES
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET state = excluded.state,
               output_path = excluded.output_path, sha256 = excluded.sha256,
               bytes = excluded.bytes, error = excluded.error, finished_at = excluded.finished_at"
        );
        self.conn()
            .execute(
                &sql,
                params![
                    j.id.as_str(),
                    j.channel_id.as_str(),
                    j.requested_by.as_ref().map(|u| u.as_str()),
                    ts(j.range.start),
                    ts(j.range.end),
                    j.state.as_str(),
                    j.output_path,
                    j.sha256,
                    j.bytes.map(|b| b as i64),
                    j.error,
                    ts(j.created_at),
                    j.finished_at.map(ts),
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn export_job(&self, id: &ExportId) -> VmsResult<ExportJob> {
        let sql = format!("SELECT {JOB_COLS} FROM export_jobs WHERE id = ?1");
        self.conn()
            .query_row(&sql, [id.as_str()], job_row)
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("export job", id))
    }

    pub fn export_jobs(&self, limit: usize) -> VmsResult<Vec<ExportJob>> {
        let sql = format!("SELECT {JOB_COLS} FROM export_jobs ORDER BY created_at DESC LIMIT ?1");
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([limit as i64], job_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    /// Jobs left running by a crash are marked failed at startup.
    pub fn fail_interrupted_exports(&self) -> VmsResult<usize> {
        self.conn()
            .execute(
                "UPDATE export_jobs SET state = 'failed', error = 'interrupted by shutdown',
                   finished_at = ?1 WHERE state IN ('queued', 'running')",
                [ts(Utc::now())],
            )
            .map_err(db_err)
    }
}
