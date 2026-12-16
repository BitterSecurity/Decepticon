//! Bounded, child-owned pipe protocol for the native desktop work host.

use std::str::FromStr;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{
    work_intake::IntakeEngine,
    work_service::{FirstMessageView, IntakeTurnView, WorkView, stdio_store_error},
    work_store::{WorkId, WorkStore},
};

// One 1 MiB message can expand sixfold through JSON escapes; leave room for metadata.
pub const MAX_FRAME_BYTES: usize = 8 * 1_048_576;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Create {
        request_id: String,
        first_message: String,
    },
    List {
        offset: u32,
        limit: u32,
    },
    Get {
        id: String,
    },
    FirstMessage {
        id: String,
    },
    Provision {
        id: String,
    },
    IntakeSend {
        id: String,
        request_id: String,
        text: String,
    },
    Timeline {
        id: String,
        after_sequence: i64,
        limit: u32,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum Payload {
    Work(WorkView),
    Works(Vec<WorkView>),
    FirstMessage(FirstMessageView),
    IntakeTurn(IntakeTurnView),
    Timeline(Vec<IntakeTurnView>),
}

#[derive(Serialize)]
struct ErrorView {
    code: &'static str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Ok { ok: Payload },
    Error { error: ErrorView },
}

fn error(code: &'static str) -> Reply {
    Reply::Error {
        error: ErrorView { code },
    }
}

fn id(raw: &str) -> Result<WorkId, Reply> {
    WorkId::from_str(raw).map_err(|_| error("invalid_input"))
}

fn found<T>(value: Option<T>) -> Result<T, Reply> {
    value.ok_or_else(|| error("not_found"))
}

async fn dispatch(
    store: &WorkStore,
    engine: &IntakeEngine,
    request: Request,
) -> Result<Payload, Reply> {
    let map = |e| error(stdio_store_error(e));
    match request {
        Request::Create {
            request_id,
            first_message,
        } => Ok(Payload::Work(
            store
                .create_from_first_message(&request_id, &first_message)
                .await
                .map_err(map)?
                .into(),
        )),
        Request::List { offset, limit } => {
            if !(1..=100).contains(&limit) {
                return Err(error("invalid_page"));
            }
            Ok(Payload::Works(
                store
                    .list_page(offset, limit)
                    .await
                    .map_err(map)?
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            ))
        }
        Request::Get { id: raw } => Ok(Payload::Work(
            found(store.get(&id(&raw)?).await.map_err(map)?)?.into(),
        )),
        Request::FirstMessage { id: raw } => Ok(Payload::FirstMessage(
            found(store.first_message(&id(&raw)?).await.map_err(map)?)?.into(),
        )),
        Request::Provision { id: raw } => {
            let work = found(store.provision(&id(&raw)?).await.map_err(map)?)?;
            if work.state == crate::work_store::WorkState::Interviewing {
                engine.dispatch(work.id.clone());
            }
            Ok(Payload::Work(work.into()))
        }
        Request::IntakeSend {
            id: raw,
            request_id,
            text,
        } => {
            let work_id = id(&raw)?;
            let turn = found(
                store
                    .submit_intake_turn(&work_id, &request_id, &text)
                    .await
                    .map_err(map)?,
            )?;
            engine.dispatch(work_id);
            Ok(Payload::IntakeTurn(turn.into()))
        }
        Request::Timeline {
            id: raw,
            after_sequence,
            limit,
        } => Ok(Payload::Timeline(
            found(
                store
                    .intake_timeline(&id(&raw)?, after_sequence, limit)
                    .await
                    .map_err(map)?,
            )?
            .into_iter()
            .map(Into::into)
            .collect(),
        )),
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "work frame too large",
        ));
    }
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut first = [0u8; 1];
    if reader.read(&mut first).await? == 0 {
        return Ok(None);
    }
    let mut header = [first[0], 0, 0, 0];
    reader.read_exact(&mut header[1..]).await?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid work frame length",
        ));
    }
    let mut bytes = vec![0u8; length];
    reader.read_exact(&mut bytes).await?;
    Ok(Some(bytes))
}

pub async fn serve(store: WorkStore) -> std::io::Result<()> {
    store
        .mark_interrupted_intake()
        .await
        .map_err(std::io::Error::other)?;
    let engine = IntakeEngine::from_env(store.clone());
    engine.resume_pending().await;
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    write_frame(&mut output, &serde_json::json!({"ready": true})).await?;
    while let Some(bytes) = read_frame(&mut input).await? {
        let request: Request = serde_json::from_slice(&bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid work request")
        })?;
        let reply = match dispatch(&store, &engine, request).await {
            Ok(ok) => Reply::Ok { ok },
            Err(error) => error,
        };
        write_frame(&mut output, &reply).await?;
    }
    Ok(())
}
