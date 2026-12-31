//! Read back a candidate checkpoint after v2 has reopened its own store.
//! The reference is a bounded API projection on stdin, never a command argument.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    thread_id: String,
    checkpoint_id: String,
    messages: Vec<Value>,
    skills_metadata: Value,
}

fn reference(input: impl Read) -> io::Result<Reference> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let invalid = || io::Error::other("invalid retained chat reference");
    let mut bytes = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid());
    }
    let expected: Reference = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let skills = &expected.skills_metadata;
    for id in [&expected.thread_id, &expected.checkpoint_id] {
        let parsed = uuid::Uuid::parse_str(id).map_err(|_| invalid())?;
        if parsed.is_nil() || parsed.to_string() != *id {
            return Err(invalid());
        }
    }
    if expected.messages.is_empty()
        || !expected
            .messages
            .iter()
            .all(|m| m["type"].is_string() && m.get("content").is_some())
        || !(skills.as_array().is_some_and(|a| !a.is_empty())
            || skills.as_object().is_some_and(|o| !o.is_empty()))
    {
        return Err(invalid());
    }
    Ok(expected)
}

fn compare(expected: &Reference, latest: &CheckpointTuple) -> io::Result<()> {
    let id = &expected.checkpoint_id;
    if latest.config.thread_id != expected.thread_id
        || !latest.config.checkpoint_ns.is_empty()
        || latest.config.checkpoint_id.as_deref() != Some(id.as_str())
        || &latest.checkpoint.id != id
    {
        return Err(io::Error::other(
            "retained root checkpoint identity differs",
        ));
    }
    for (name, wanted, error) in [
        (
            "messages",
            Value::Array(expected.messages.clone()),
            "retained messages differ",
        ),
        (
            "skills_metadata",
            expected.skills_metadata.clone(),
            "retained skill metadata differs",
        ),
    ] {
        let channel = latest
            .checkpoint
            .channel_values
            .get(name)
            .filter(|v| {
                !v.is_empty_marker() && latest.checkpoint.channel_versions.contains_key(name)
            })
            .ok_or_else(|| io::Error::other(error))?;
        // Use the same message expansion as the pinned HTTP state endpoint.
        if quantum_agent_api::jsonfmt::lc(channel.to_value()) != wanted {
            return Err(io::Error::other(error));
        }
    }
    Ok(())
}

pub(super) fn check(target: &TargetDb) -> io::Result<()> {
    let expected = reference(io::stdin().lock())?;
    require_public_search_path(&target.uri)?;
    require_stopped(&target.uri, "target")?;
    target_schema::require_meta_schema_current(target)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let pg = PgSaver::connect(&target.uri, 1)
                .await
                .map_err(|_| io::Error::other("cannot open retained checkpoint store"))?;
            let latest = Saver::new(pg)
                .get_tuple(&CheckpointConfig::new(&expected.thread_id, "", None))
                .await
                .map_err(|_| io::Error::other("cannot read retained checkpoint"))?
                .ok_or_else(|| io::Error::other("retained root checkpoint is missing"))?;
            compare(&expected, &latest)
        })?;
    println!("retained root checkpoint matches candidate messages and skill metadata");
    Ok(())
}
