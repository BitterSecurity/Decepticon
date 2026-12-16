use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use serde::Serialize;
use sqlx::Row;

use super::{ClaimedWorkRun, Result, WorkId, WorkRunEventData, WorkStore, WorkStoreError};
use crate::artifact::sha256_hex;

pub(crate) const MAX_BROWSER_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_FRAMES_PER_RUN: i64 = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BrowserFrameCandidate {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub instance_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct BrowserFrameDetail {
    pub event_sequence: i64,
    pub sha256: String,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    pub data_b64: String,
    pub created_at: String,
}

pub(crate) fn valid_id(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 33
        || &bytes[..8] != b"\x89PNG\r\n\x1a\n"
        || &bytes[8..12] != b"\0\0\0\r"
        || &bytes[12..16] != b"IHDR"
    {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || bytes[24] != 8
        || !matches!(bytes[25], 2 | 6)
        || !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82")
    {
        return None;
    }
    Some((width, height))
}

pub(crate) fn validate_frame(candidate: &BrowserFrameCandidate, content: &[u8]) -> bool {
    candidate.path.starts_with("/workspace/evidence/browser/")
        && candidate.path.len() <= 1024
        && !candidate
            .path
            .trim_start_matches('/')
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        && valid_id(&candidate.sha256, 64)
        && valid_id(&candidate.instance_id, 32)
        && !content.is_empty()
        && content.len() <= MAX_BROWSER_FRAME_BYTES
        && candidate.bytes == content.len() as u64
        && sha256_hex(content) == candidate.sha256
        && png_dimensions(content).is_some()
}

impl WorkStore {
    pub(crate) async fn append_browser_frame(
        &self,
        claim: &ClaimedWorkRun,
        candidate: &BrowserFrameCandidate,
        content: &[u8],
    ) -> Result<i64> {
        if !validate_frame(candidate, content) || claim.generation.is_empty() {
            return Err(WorkStoreError::InvalidInput("invalid browser frame"));
        }
        let mut tx = self.pool.begin().await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM work_browser_frames WHERE intent_id = ? AND generation = ?",
        )
        .bind(&claim.intent.id)
        .bind(&claim.generation)
        .fetch_one(&mut *tx)
        .await?;
        if count >= MAX_FRAMES_PER_RUN {
            return Err(WorkStoreError::InvalidInput("browser frame limit reached"));
        }
        let payload = serde_json::to_string(&WorkRunEventData::BrowserFrame {
            sha256: candidate.sha256.clone(),
            bytes: candidate.bytes,
        })
        .map_err(|_| WorkStoreError::InvalidInput("invalid browser frame event"))?;
        let sequence: Option<i64> = sqlx::query_scalar("INSERT INTO work_run_events (intent_id, generation, kind, payload, created_at) SELECT id, run_generation, 'browser_frame', ?, ? FROM work_run_intents WHERE work_id = ? AND id = ? AND run_generation = ? AND state = 'claimed' RETURNING sequence")
            .bind(payload).bind(Utc::now().to_rfc3339())
            .bind(claim.intent.work_id.as_str()).bind(&claim.intent.id).bind(&claim.generation)
            .fetch_optional(&mut *tx).await?;
        let sequence = sequence.ok_or(WorkStoreError::NeedsAttention)?;
        sqlx::query("INSERT INTO work_browser_frames (event_sequence, work_id, intent_id, generation, instance_id, path, sha256, content) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(sequence).bind(claim.intent.work_id.as_str()).bind(&claim.intent.id)
            .bind(&claim.generation).bind(&candidate.instance_id).bind(&candidate.path)
            .bind(&candidate.sha256).bind(content).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(sequence)
    }

    pub async fn browser_frame_detail(
        &self,
        work_id: &WorkId,
        event_sequence: i64,
    ) -> Result<Option<BrowserFrameDetail>> {
        if event_sequence <= 0 {
            return Err(WorkStoreError::InvalidInput("invalid browser frame event"));
        }
        let row = sqlx::query("SELECT f.content, f.sha256, f.path, f.instance_id, f.intent_id, f.generation, e.payload, e.created_at FROM work_browser_frames f JOIN work_run_events e ON e.sequence = f.event_sequence AND e.intent_id = f.intent_id AND e.generation = f.generation AND e.kind = 'browser_frame' WHERE f.work_id = ? AND f.event_sequence = ?")
            .bind(work_id.as_str()).bind(event_sequence).fetch_optional(&self.pool).await?;
        let Some(row) = row else { return Ok(None) };
        let content: Vec<u8> = row.try_get("content")?;
        let sha256: String = row.try_get("sha256")?;
        let candidate = BrowserFrameCandidate {
            path: row.try_get("path")?,
            sha256: sha256.clone(),
            bytes: content.len() as u64,
            instance_id: row.try_get("instance_id")?,
        };
        if !validate_frame(&candidate, &content) {
            return Err(WorkStoreError::InvalidStoredState(
                "browser frame integrity failed".into(),
            ));
        }
        let payload: String = row.try_get("payload")?;
        let event: WorkRunEventData = serde_json::from_str(&payload).map_err(|_| {
            WorkStoreError::InvalidStoredState("invalid browser frame event".into())
        })?;
        if !matches!(event, WorkRunEventData::BrowserFrame { sha256: hash, bytes } if hash == sha256 && bytes == content.len() as u64)
        {
            return Err(WorkStoreError::InvalidStoredState(
                "browser frame event mismatch".into(),
            ));
        }
        let (width, height) = png_dimensions(&content).expect("validated PNG");
        Ok(Some(BrowserFrameDetail {
            event_sequence,
            sha256,
            bytes: content.len() as u64,
            width,
            height,
            data_b64: STANDARD.encode(content),
            created_at: row.try_get("created_at")?,
        }))
    }
}
