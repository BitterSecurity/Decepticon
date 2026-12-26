//! Quantum Agent checkpointers, stores and caches: the saver contract,
//! the in-memory saver, the long-term store ([`store`]) and the node cache ([`cache`]). The
//! SQLite and Postgres backends are the `quantum-agent-checkpoint-sqlite` and
//! `quantum-agent-checkpoint-postgres` crates.
//!
//! Two faces over one storage:
//! - the public contract ([`Saver::get_tuple`], [`Saver::put_checkpoint`], [`Saver::list_tuples`],
//!   [`Saver::put_writes_typed`], delete/copy/prune, delta history): values are serialized
//!   [`Typed`] bytes and versions/metadata are kept exactly as given;
//! - the engine's fast path (`put`/`get`/`list`/`latest`/`put_writes`): versions are
//!   [`Version`]s and values msgpack-encoded JSON.
//!
//! A checkpoint written through either face reads through the other.

#![forbid(unsafe_code)]

mod internal;

pub(crate) use internal::*;
pub use internal::{pycompat, time, value};

pub use ::indexmap;

/// `langgraph.checkpoint.base`: the saver contract, checkpoint records and the [`Saver`] handle.
pub mod base {
    pub use crate::internal::custom::{
        BaseCheckpointSaver, ExampleSaver, default_delta_channel_history,
    };
    pub use crate::internal::{
        BoxFuture, Checkpoint, CheckpointConfig, CheckpointSaver, CheckpointTuple, Ckpt,
        DELTA_SNAPSHOT_KEY, DeltaHistory, HELPERS_LATEST_VERSION, Loaded, PendingWrite,
        PruneStrategy, Saver, SyncCheckpointSaver, Ts, checkpoint_metadata, copy_checkpoint,
        create_checkpoint, delta_snapshot_of, empty_checkpoint, get_checkpoint_id,
        get_checkpoint_metadata, get_serializable_checkpoint_metadata, is_transient, special_idx,
        version_of,
    };

    /// `langgraph.checkpoint.base.id`: checkpoint ids.
    pub mod id {
        pub use crate::internal::new_ckpt_id;
    }
}

/// `langgraph.checkpoint.memory`.
pub mod memory {
    pub use crate::internal::memory::MemorySaver;
}

/// `langgraph.checkpoint.serde`: typed serialization of channel values.
pub mod serde {
    pub use crate::internal::{Serde, Typed, b64, ser, unb64};

    /// `langgraph.checkpoint.serde.jsonplus`.
    pub mod jsonplus {
        pub use crate::internal::jsonplus::*;
    }

    /// `langgraph.checkpoint.serde.encrypted`.
    pub mod encrypted {
        pub use crate::internal::{AesEax, Cipher, MetaCodec, RotatingCipher};
    }
}

/// `langgraph.store`: the long-term memory store.
pub mod store {
    /// `langgraph.store.base`.
    pub mod base {
        pub use crate::internal::store::{
            BaseStore, Embeddings, ExampleStore, IndexConfig, IndexSpec, Item, MatchCondition, Op,
            OpResult, SearchItem, Store, StoreValueCodec, TtlConfig, compare_values, cosine,
            does_match, get_text_at_path, py_json, tokenize_path, validate_labels,
            validate_namespace, validate_op,
        };
    }

    /// `langgraph.store.memory`.
    pub mod memory {
        pub use crate::internal::store::memory::InMemoryStore;
    }
}

/// `langgraph.cache`: the node cache.
pub mod cache {
    /// `langgraph.cache.base`.
    pub mod base {
        pub use crate::internal::cache::BaseCache;
    }

    /// `langgraph.cache.memory`.
    pub mod memory {
        pub use crate::internal::cache::InMemoryCache;
    }

    /// `langgraph.cache.redis`.
    #[cfg(feature = "redis")]
    pub mod redis {
        pub use crate::internal::cache::RedisCache;
    }
}

#[doc(hidden)]
pub mod __private {
    pub use crate::internal::cache::{decode_writes, encode_writes};
    pub use crate::internal::{merge_scalar_metadata, saver_error, value_of};
}
