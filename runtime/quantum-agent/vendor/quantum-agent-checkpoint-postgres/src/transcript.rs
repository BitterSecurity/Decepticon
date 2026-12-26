//! A messages-only storage projection. Serialization, decryption, checkpoint ancestry
//! and reducer semantics remain the engine's existing implementation.
use crate::saver::{PgSaver, pg_fail};
use quantum_agent_checkpoint::base::{CheckpointConfig, CheckpointTuple};
use quantum_agent_checkpoint::value::Error;
use tokio_postgres::types::Type;

impl PgSaver {
    pub(crate) async fn messages_tuple(
        &self,
        config: &CheckpointConfig,
        channels: &[String],
    ) -> Result<Option<CheckpointTuple>, Error> {
        let connection = self.conn().await.map_err(pg_fail)?;
        let parent = if self.shallow {
            "NULL::text"
        } else {
            "c.parent_checkpoint_id"
        };
        let id = if self.shallow {
            "(c.checkpoint->>'id')"
        } else {
            "c.checkpoint_id"
        };
        let version = if self.shallow {
            ""
        } else {
            " AND b.version=c.checkpoint->'channel_versions'->>b.channel"
        };
        let selected_id = if self.shallow {
            None
        } else {
            config.checkpoint_id.as_deref()
        };
        // Project inline values as well as blobs: a large primitive/files value
        // must not cross this boundary merely because it was stored inline.
        let sql = format!(
            r#"
SELECT c.thread_id, c.checkpoint_ns, {id} AS checkpoint_id,
       {parent} AS parent_checkpoint_id, c.metadata,
       (c.checkpoint - 'channel_values') || jsonb_build_object('channel_values',
           COALESCE((SELECT jsonb_object_agg(key,value)
                       FROM jsonb_each(c.checkpoint->'channel_values')
                      WHERE key=ANY($4::text[])), '{{}}'::jsonb)) AS checkpoint,
       (SELECT array_agg(array[b.channel::bytea,b.type::bytea,b.blob])
          FROM checkpoint_blobs b WHERE b.thread_id=c.thread_id
           AND b.checkpoint_ns=c.checkpoint_ns AND b.channel=ANY($4::text[]){version}) AS channel_values,
       (SELECT array_agg(array[w.task_id::text::bytea,w.channel::bytea,w.type::bytea,w.blob,
                               convert_to(w.task_path,'UTF8'),w.idx::text::bytea])
          FROM checkpoint_writes w WHERE w.thread_id=c.thread_id
           AND w.checkpoint_ns=c.checkpoint_ns AND w.checkpoint_id={id}
           AND w.channel=ANY($4::text[])) AS pending_writes
  FROM checkpoints c WHERE c.thread_id=$1 AND c.checkpoint_ns=$2
   AND ($3::text IS NULL OR {id}=$3)
 ORDER BY {id} DESC LIMIT 1"#
        );
        let rows = connection
            .client()
            .query_typed(
                &sql,
                &[
                    (&config.thread_id, Type::TEXT),
                    (&config.checkpoint_ns, Type::TEXT),
                    (&selected_id, Type::TEXT),
                    (&channels, Type::TEXT_ARRAY),
                ],
            )
            .await
            .map_err(pg_fail)?;
        Ok(rows.first().map(Self::tuple_row))
    }
}
