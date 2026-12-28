//! LangGraph HTTP and SSE client: the requests, retries and stream parsing of
//! `@langchain/langgraph-sdk` 1.9 that the terminal client depends on.

mod auth;
mod caller;
mod client;
mod live_text;
mod recovery;
mod sse;
mod stream;

pub use auth::{api_key, with_api_key};
pub use client::{GraphApi, JoinOptions, LangGraphClient, RunPayload, ThreadSearch};
pub use live_text::LiveMessageText;
pub use recovery::{RecoverOptions, recover_stream};
pub use sse::StreamPart;

use futures::future::LocalBoxFuture;
use futures::stream::LocalBoxStream;

use crate::error::Result;

pub type ApiFuture<T> = LocalBoxFuture<'static, Result<T>>;
pub type EventStream = LocalBoxStream<'static, Result<StreamPart>>;
