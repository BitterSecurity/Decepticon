//! Decepticon telemetry gateway, a Cloudflare Worker.
//!
//! The single public, unauthenticated ingest endpoint for the telemetry of the
//! open-source client. It holds the PostHog key so that clients never do, and
//! refuses what an analytics service cannot: batches outside the schema and
//! raw addresses, hosts or credentials in their text. The client's address is
//! never forwarded.

pub mod gateway;
pub mod json;
pub mod posthog;
pub mod schema;
pub mod tierc;
#[cfg(target_arch = "wasm32")]
mod worker;
