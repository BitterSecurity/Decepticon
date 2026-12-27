//! Consent for the basic telemetry tier, which also sends message text now.

use super::Ctx;
use crate::internal::config;
use crate::internal::platform::go::{self, Result};
use crate::internal::ui::Question;

/// A new date asks every user again after a policy change.
pub const TELEMETRY_POLICY_ID: &str = "telemetry-policy-2026-12";

/// A choice made while the basic tier sent only structural statistics.
pub(super) const PREVIOUS_POLICY_ID: &str = "telemetry-policy-2026-06";

/// A start without a terminal turned sharing off until the user can answer.
pub(super) const HOLD_ID: &str = "telemetry-hold-2026-12";

pub const TELEMETRY_CONSENT_TITLE: &str =
    "Share basic telemetry, including your masked objectives?";

pub const TELEMETRY_CONSENT_BLURB: &str = "\
Decepticon is free and open source. Sharing usage helps fund and improve\n\
it and builds a corpus to train future open offensive-security agents.\n\
\n\
Yes turns on the basic tier, which sends:\n\
\x20 • structural stats (tools used, finding severity/CWE, phase)\n\
\x20 • reasoning steps: the objectives and messages you write, the agent's\n\
\x20   reasoning, the commands it runs and what they return\n\
\n\
Basic telemetry includes the objectives and messages you write.\n\
Identifiers are masked (10.0.0.5 -> <HOST_1>, acme.com -> <DOMAIN_1>).\n\
Masking is best-effort: recognized identifiers become placeholders,\n\
a step that still looks like an identifier is dropped, and other\n\
names or details in free text can remain. Your IP is dropped at the\n\
gateway.\n\
\n\
No writes DECEPTICON_TELEMETRY=off and nothing is sent. Change anytime\n\
in ~/.decepticon/.env: DECEPTICON_TELEMETRY=basic sends structural stats\n\
and masked reasoning, =off sends nothing. `decepticon-cli telemetry off` or DO_NOT_TRACK=1\n\
also turn it off.";

const KEY: &str = "DECEPTICON_TELEMETRY";

const ENABLED: &str = "Telemetry: basic tier enabled (your objectives and agent reasoning, identifiers masked best-effort). Disable anytime with DECEPTICON_TELEMETRY=off or DO_NOT_TRACK=1.";
const HELD: &str = "Telemetry: turned off. The basic tier now includes the objectives and messages you write; run `decepticon start` in a terminal to choose.";

pub(super) fn apply_telemetry_reconsent(ctx: &mut Ctx) -> Result<String> {
    if opted_out(ctx) {
        return Ok(String::new());
    }
    // An earlier "off" or "research" still means the same. An "off" that the
    // hold wrote is not a choice, so the user is asked.
    let held = ctx.acked(HOLD_ID) && !ctx.acked(TELEMETRY_POLICY_ID);
    if ctx.acked(PREVIOUS_POLICY_ID) && !shares_as_basic(ctx) && !held {
        return Ok(String::new());
    }
    let consent = (ctx.confirm)(&Question {
        title: TELEMETRY_CONSENT_TITLE,
        description: TELEMETRY_CONSENT_BLURB,
        affirmative: "Yes, share",
        negative: "No, keep it off (recommended)",
    });
    // An aborted question agrees to nothing.
    let consent = consent.unwrap_or(false);
    set_mode(ctx, if consent { "basic" } else { "off" })?;
    let note = if consent {
        ENABLED
    } else {
        "Telemetry: kept off."
    };
    Ok(note.to_string())
}

/// For starts that cannot ask. An upgraded installation would otherwise send
/// text that nobody agreed to share. Editing the setting back to "basic" does
/// not count as an answer.
pub(super) fn hold_telemetry_until_reconsent(ctx: &mut Ctx) -> Result<String> {
    if ctx.is_tty || ctx.acked(TELEMETRY_POLICY_ID) || !shares_as_basic(ctx) {
        return Ok(String::new());
    }
    set_mode(ctx, "off")?;
    ctx.ack(HOLD_ID)?;
    Ok(HELD.to_string())
}

fn set_mode(ctx: &mut Ctx, mode: &str) -> Result<()> {
    config::set_env_key(&ctx.env_path, KEY, mode)?;
    ctx.env.insert(KEY.to_string(), mode.to_string());
    Ok(())
}

/// `DO_NOT_TRACK`, or the marker that `decepticon-cli telemetry off` writes.
fn opted_out(ctx: &Ctx) -> bool {
    let setting = ctx.env.get("DO_NOT_TRACK").map_or("", String::as_str);
    truthy(&go::getenv("DO_NOT_TRACK"))
        || truthy(setting)
        || go::exists(ctx.home.join("telemetry").join("opt_out"))
}

fn shares_as_basic(ctx: &Ctx) -> bool {
    let mode = ctx.env.get(KEY).map_or("", String::as_str);
    mode.trim().eq_ignore_ascii_case("basic")
}

fn truthy(value: &str) -> bool {
    let value = value.trim().to_lowercase();
    matches!(value.as_str(), "1" | "true" | "yes" | "on")
}
