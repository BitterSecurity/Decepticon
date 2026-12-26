//! A read-only messages projection for the engine's unchanged state/delta reconstruction.
//! Selected message blobs may be fully decoded/decrypted by the existing serializer.
use super::custom::{BaseCheckpointSaver, default_delta_channel_history};
use super::*;

pub(super) struct MessagesOnly {
    pub saver: Saver,
    pub channels: Vec<String>,
}

fn read_only() -> Error {
    fail(
        "NotImplementedError",
        "the messages checkpoint view is read-only",
    )
}

impl BaseCheckpointSaver for MessagesOnly {
    fn get_tuple(
        &self,
        config: CheckpointConfig,
    ) -> BoxFut<Result<Option<CheckpointTuple>, Error>> {
        let inner = self.saver.clone();
        let channels = self.channels.clone();
        Box::pin(async move { inner.0.messages_tuple(&config, &channels).await })
    }

    fn list(
        &self,
        _config: Option<CheckpointConfig>,
        _filter: Option<Map<String, Value>>,
        _before: Option<CheckpointConfig>,
        _limit: Option<usize>,
    ) -> BoxFut<Result<Vec<CheckpointTuple>, Error>> {
        Box::pin(async { Err(read_only()) })
    }

    fn put(
        &self,
        _config: CheckpointConfig,
        _checkpoint: Checkpoint,
        _metadata: Value,
        _new_versions: IndexMap<String, Value>,
    ) -> BoxFut<Result<CheckpointConfig, Error>> {
        Box::pin(async { Err(read_only()) })
    }

    fn put_writes(
        &self,
        _config: CheckpointConfig,
        _writes: Vec<(String, Typed)>,
        _task_id: String,
        _task_path: String,
    ) -> BoxFut<Result<(), Error>> {
        Box::pin(async { Err(read_only()) })
    }

    fn serde(&self) -> Serde {
        self.saver.0.serde().unwrap_or_default()
    }

    fn get_delta_channel_history(
        self: Arc<Self>,
        config: CheckpointConfig,
        channels: Vec<String>,
    ) -> Option<BoxFut<Result<IndexMap<String, DeltaHistory>, Error>>> {
        Some(Box::pin(async move {
            if !channels.iter().any(|channel| channel == "messages") {
                return Ok(IndexMap::new());
            }
            // Reuse the standard parent traversal and chronological pending-write
            // ordering. get_tuple above restricts each read at the storage boundary.
            let history = MessagesOnly {
                saver: self.saver.clone(),
                channels: vec!["messages".into()],
            };
            default_delta_channel_history(&history, &config, &["messages".to_owned()]).await
        }))
    }
}
