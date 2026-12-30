//! Native commands for the model that answers intake. The bundled work service
//! owns validation, the connection test and the private key file.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::work::WorkRuntime;

/// The service allows the model 60 seconds to answer the connection test.
const SAVE_TIMEOUT: Duration = Duration::from_secs(75);
const READ_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize, Serialize)]
pub(crate) struct ModelSettings {
    base_url: String,
    model: String,
    has_key: bool,
}

#[derive(Deserialize)]
struct Reply {
    model: Option<ModelSettings>,
    error: Option<String>,
}

async fn run(
    runtime: &WorkRuntime,
    command: &str,
    input: &[u8],
    limit: Duration,
) -> Result<Option<ModelSettings>, String> {
    let output = runtime.run_command(command, input, limit).await?;
    let reply: Reply =
        serde_json::from_slice(&output).map_err(|_| "Invalid model settings reply")?;
    match reply.error {
        Some(error) => Err(error),
        None => Ok(reply.model),
    }
}

#[tauri::command]
pub(crate) async fn model_settings(
    runtime: State<'_, WorkRuntime>,
) -> Result<Option<ModelSettings>, String> {
    run(&runtime, "--model-settings", &[], READ_TIMEOUT).await
}

#[tauri::command]
pub(crate) async fn model_save(
    runtime: State<'_, WorkRuntime>,
    base_url: String,
    model: String,
    api_key: Option<String>,
) -> Result<ModelSettings, String> {
    save(&runtime, base_url, model, api_key).await
}

pub(crate) async fn save(
    runtime: &WorkRuntime,
    base_url: String,
    model: String,
    api_key: Option<String>,
) -> Result<ModelSettings, String> {
    // A running service sees the change as an operator retry and answers
    // failed messages again, so start it before saving.
    runtime.intake_status().await?;
    let request = serde_json::json!({"base_url": base_url, "model": model, "api_key": api_key});
    let saved = run(
        runtime,
        "--save-model",
        request.to_string().as_bytes(),
        SAVE_TIMEOUT,
    )
    .await?
    .ok_or("Invalid model settings reply")?;
    if !runtime.intake_status().await?.configured {
        return Err("The model was saved, but the local service could not load it.".into());
    }
    Ok(saved)
}
