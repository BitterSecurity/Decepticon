use std::{
    path::{Path, PathBuf},
    process,
};

use decepticon_ui_api::{
    ConnectionDetails, ConnectionMode, ExecutionContent, ExecutionContentFields, ExecutionQuestion,
    IntakeTurn, Work, WorkApi,
};
use decepticon_ui_state::{
    AppState, ExecutionPollTarget, IntakePollTarget, spawn_execution_poller, spawn_intake_poller,
};
use dioxus::{
    html::{Key, Modifiers, traits::ModifiersInteraction},
    prelude::*,
};
use dioxus_desktop::{
    Config,
    tao::{
        dpi::LogicalSize,
        event::{Event, WindowEvent},
        window::WindowBuilder,
    },
};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Launcher,
    NewEngagement,
    Work,
    Execution,
    Settings,
}

const APP_CSS: &str = r#"
:root {
  color-scheme: light dark;
  font-family: Inter, ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  font-synthesis: none;
  text-rendering: optimizeLegibility;
  --canvas: #f6f7f9;
  --surface: #ffffff;
  --surface-subtle: #f0f2f5;
  --ink: #171a21;
  --muted: #697180;
  --line: #e1e5ea;
  --accent: #263b63;
  --accent-soft: #e8edf7;
  --good: #16845b;
  --warning: #a75c12;
  --danger: #a63838;
  --danger-border: #b93f3f;
  --danger-wash: #c44545;
  --focus: #7189bd;
  --primary: #1c2b47;
  --primary-hover: #2a3f65;
  --primary-ink: #ffffff;
  --budget-high: #d88921;
  --budget-exhausted: #c63e3e;
  --service-warning: #c28a43;
}
@media (prefers-color-scheme: dark) {
  :root {
    --canvas: #101318;
    --surface: #171b22;
    --surface-subtle: #20252e;
    --ink: #f1f3f7;
    --muted: #9aa3b1;
    --line: #2d333d;
    --accent: #c6d5f4;
    --accent-soft: #29364c;
    --good: #64c99e;
    --warning: #f1aa5e;
    --danger: #ffc0bc;
    --danger-border: #a74646;
    --danger-wash: #d94848;
    --focus: #a9bee9;
    --primary: #c6d5f4;
    --primary-hover: #d8e3f8;
    --primary-ink: #141820;
    --budget-high: #efae4f;
    --budget-exhausted: #ed6868;
    --service-warning: #f1aa5e;
  }
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--canvas); color: var(--ink); }
button, input, textarea { font: inherit; }
.app-shell { min-height: 100vh; display: grid; grid-template-columns: 286px minmax(0, 1fr); }
.sidebar { display: flex; flex-direction: column; gap: 26px; padding: 24px 18px; border-right: 1px solid var(--line); background: var(--surface); }
.brand { display: flex; align-items: center; gap: 12px; padding: 2px 8px; }
.brand-mark { width: 34px; height: 34px; display: grid; place-items: center; border-radius: 11px; color: #fff; background: #172238; font-size: 15px; font-weight: 800; letter-spacing: -1px; }
.brand-name { font-size: 12px; font-weight: 800; letter-spacing: .17em; }
.brand-subtitle { margin-top: 3px; color: var(--muted); font-size: 11px; }
.section-label { padding: 0 9px; color: var(--muted); font-size: 10px; font-weight: 750; letter-spacing: .13em; text-transform: uppercase; }
.work-list { display: grid; gap: 5px; margin-top: 11px; }
.work-item { min-width: 0; padding: 11px 10px; border: 1px solid transparent; border-radius: 11px; }
.work-item:hover { background: var(--surface-subtle); }
.work-title { overflow: hidden; color: var(--ink); font-size: 12px; font-weight: 650; text-overflow: ellipsis; white-space: nowrap; }
.work-meta { display: flex; align-items: center; gap: 7px; margin-top: 7px; color: var(--muted); font-size: 10px; }
.state-dot { width: 6px; height: 6px; flex: 0 0 6px; border-radius: 50%; background: var(--good); }
.state-dot.attention { background: var(--warning); }
.empty-sidebar { margin: 11px 9px; color: var(--muted); font-size: 12px; line-height: 1.55; }
.sidebar-footer { margin-top: auto; padding: 13px 10px; border: 1px solid var(--line); border-radius: 12px; }
.service-label { color: var(--muted); font-size: 10px; font-weight: 700; letter-spacing: .1em; text-transform: uppercase; }
.service-state { display: flex; align-items: center; gap: 8px; margin-top: 10px; font-size: 12px; font-weight: 650; }
.service-indicator { width: 8px; height: 8px; border-radius: 50%; background: var(--service-warning); }
.service-indicator.ready { background: var(--good); }
.service-path { overflow: hidden; margin-top: 7px; color: var(--muted); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10px; text-overflow: ellipsis; white-space: nowrap; }
.main { min-width: 0; padding: 28px clamp(24px, 5vw, 72px) 48px; }
.topline { display: flex; align-items: center; justify-content: space-between; color: var(--muted); font-size: 11px; }
.local-tag { display: inline-flex; align-items: center; gap: 7px; padding: 7px 10px; border: 1px solid var(--line); border-radius: 999px; background: var(--surface); }
.local-tag::before { width: 6px; height: 6px; border-radius: 50%; background: var(--good); content: ""; }
.hero { max-width: 780px; margin: clamp(64px, 11vh, 124px) auto 0; }
.eyebrow { color: var(--muted); font-size: 10px; font-weight: 750; letter-spacing: .15em; text-transform: uppercase; }
h1 { max-width: 710px; margin: 13px 0 13px; font-size: clamp(36px, 5vw, 58px); font-weight: 650; letter-spacing: -.055em; line-height: 1.08; }
.intro { max-width: 565px; margin: 0; color: var(--muted); font-size: 15px; line-height: 1.7; }
.overview { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; margin-top: 42px; }
.overview-card { min-height: 134px; padding: 19px; border: 1px solid var(--line); border-radius: 15px; background: var(--surface); }
.card-label { color: var(--muted); font-size: 10px; font-weight: 700; letter-spacing: .12em; text-transform: uppercase; }
.card-value { margin-top: 17px; font-size: 26px; font-weight: 620; letter-spacing: -.04em; }
.card-note { margin-top: 5px; color: var(--muted); font-size: 11px; }
.list-section { margin-top: 42px; }
.list-heading { display: flex; align-items: baseline; justify-content: space-between; padding-bottom: 12px; border-bottom: 1px solid var(--line); }
.list-heading h2 { margin: 0; font-size: 14px; font-weight: 700; }
.list-heading span { color: var(--muted); font-size: 11px; }
.list-body { display: grid; gap: 9px; padding-top: 13px; }
.work-card { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 15px 16px; border: 1px solid var(--line); border-radius: 12px; background: var(--surface); }
.work-card-title { overflow: hidden; font-size: 13px; font-weight: 650; text-overflow: ellipsis; white-space: nowrap; }
.work-card-id { margin-top: 5px; color: var(--muted); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10px; }
.badge { flex: 0 0 auto; padding: 6px 9px; border: 1px solid var(--line); border-radius: 999px; color: var(--muted); font-size: 10px; font-weight: 650; }
.badge.attention { border-color: color-mix(in srgb, var(--warning) 30%, var(--line)); color: var(--warning); }
.empty-state { display: grid; place-items: center; min-height: 126px; padding: 18px; border: 1px dashed var(--line); border-radius: 13px; color: var(--muted); font-size: 12px; text-align: center; }
.loading { display: inline-flex; align-items: center; gap: 10px; color: var(--muted); }
.spinner { width: 13px; height: 13px; border: 2px solid var(--line); border-top-color: var(--accent); border-radius: 50%; animation: spin .8s linear infinite; }
.error { margin-top: 22px; padding: 13px 15px; border: 1px solid color-mix(in srgb, var(--danger-border) 42%, var(--line)); border-radius: 11px; color: var(--danger); background: color-mix(in srgb, var(--danger-wash) 8%, var(--surface)); font-size: 12px; }
@keyframes spin { to { transform: rotate(360deg); } }
:focus-visible { outline: 2px solid var(--focus); outline-offset: 3px; }
@media (max-width: 800px) { .app-shell { grid-template-columns: 230px minmax(0, 1fr); } .main { padding-right: 24px; padding-left: 24px; } }
@media (max-width: 620px) { .app-shell { grid-template-columns: 1fr; } .sidebar { gap: 15px; border-right: 0; border-bottom: 1px solid var(--line); padding: 14px; } .work-list, .sidebar-footer { display: none; } .main { padding: 22px 16px 40px; } .hero { margin-top: 54px; } .overview { grid-template-columns: 1fr; } }
.primary { display: inline-flex; align-items: center; justify-content: center; gap: 9px; min-height: 40px; padding: 0 15px; border: 1px solid var(--primary); border-radius: 10px; color: var(--primary-ink); background: var(--primary); font-size: 12px; font-weight: 650; cursor: pointer; }
.primary:hover:not(:disabled) { background: var(--primary-hover); }
.primary:disabled { opacity: .55; cursor: progress; }
.secondary { display: inline-flex; align-items: center; justify-content: center; min-height: 35px; padding: 0 12px; border: 1px solid var(--line); border-radius: 9px; color: var(--ink); background: var(--surface); font-size: 11px; font-weight: 600; cursor: pointer; }
.nav-new { width: 100%; margin-top: 3px; }
.nav-work { display: block; width: 100%; text-align: left; background: transparent; cursor: pointer; }
.nav-work.active { border-color: var(--line); background: var(--surface-subtle); }
.main-shell { width: min(100%, 920px); margin: 0 auto; }
.view-header { display: flex; align-items: center; justify-content: space-between; gap: 18px; margin: 35px 0 24px; }
.view-header h1 { margin: 6px 0 0; font-size: clamp(27px, 4vw, 39px); letter-spacing: -.045em; }
.view-header p { margin: 9px 0 0; color: var(--muted); font-size: 12px; line-height: 1.6; }
.composer-card { padding: 20px; border: 1px solid var(--line); border-radius: 15px; background: var(--surface); }
.composer-label { display: block; margin-bottom: 10px; font-size: 11px; font-weight: 700; }
.text-input { display: block; width: 100%; min-height: 150px; resize: vertical; padding: 13px 14px; border: 1px solid var(--line); border-radius: 10px; outline: none; color: var(--ink); background: var(--surface-subtle); font-size: 13px; line-height: 1.6; }
.text-input:focus { border-color: var(--focus); box-shadow: 0 0 0 3px color-mix(in srgb, var(--focus) 17%, transparent); }
.composer-footer { display: flex; align-items: center; justify-content: space-between; gap: 16px; margin-top: 13px; }
.composer-hint { color: var(--muted); font-size: 10px; line-height: 1.5; }
.setup-empty { max-width: 620px; padding: 22px; border: 1px solid var(--line); border-radius: 14px; background: var(--surface); }
.setup-icon { width: 34px; height: 34px; display: grid; place-items: center; border-radius: 11px; color: var(--warning); background: color-mix(in srgb, var(--warning) 12%, var(--surface)); font-size: 17px; font-weight: 750; }
.setup-empty h2 { margin: 16px 0 7px; font-size: 17px; }
.setup-empty p { margin: 0; color: var(--muted); font-size: 12px; line-height: 1.65; }
.setup-empty code { color: var(--ink); }
.timeline { display: grid; align-content: start; gap: 19px; min-height: 280px; max-height: calc(100vh - 375px); overflow-y: auto; padding: 18px 4px 22px; }
.chat-layout { display: flex; min-height: 0; flex-direction: column; }
.chat-layout .timeline { order: 1; }
.chat-layout .chat-composer { order: 2; }
.message-row { display: flex; flex-direction: column; gap: 7px; }
.message-row.user { align-items: flex-end; }
.message-row.assistant { align-items: flex-start; }
.message-label { padding: 0 4px; color: var(--muted); font-size: 10px; font-weight: 650; }
.bubble { max-width: min(84%, 700px); padding: 12px 15px; border: 1px solid var(--line); border-radius: 14px; color: var(--ink); background: var(--surface); font-size: 13px; line-height: 1.65; white-space: pre-wrap; overflow-wrap: anywhere; }
.user .bubble { border-color: transparent; border-bottom-right-radius: 5px; color: var(--primary-ink); background: var(--primary); }
.assistant .bubble { border-bottom-left-radius: 5px; }
.waiting-bubble { max-width: min(84%, 700px); padding: 11px 14px; border: 1px dashed var(--line); border-radius: 12px; color: var(--muted); background: var(--surface-subtle); font-size: 11px; line-height: 1.55; }
.timeline-empty { align-self: center; justify-self: center; max-width: 370px; color: var(--muted); font-size: 12px; line-height: 1.6; text-align: center; }
.chat-composer { padding: 12px; border: 1px solid var(--line); border-radius: 14px; background: var(--surface); }
.chat-input { display: block; width: 100%; min-height: 72px; resize: vertical; padding: 10px 11px; border: 0; outline: 0; color: var(--ink); background: transparent; font-size: 13px; line-height: 1.55; }
.chat-input::placeholder { color: var(--muted); }
.chat-footer { display: flex; align-items: center; justify-content: space-between; gap: 16px; padding: 8px 2px 0; border-top: 1px solid var(--line); }
.poll-note { color: var(--muted); font-size: 10px; }
.poll-note.error-text { color: var(--danger); }
.detail-title { overflow: hidden; max-width: 340px; margin: 0; font-size: 15px; font-weight: 650; text-overflow: ellipsis; white-space: nowrap; }
.view-actions { display: flex; flex-wrap: wrap; gap: 8px; }
.run-banner { margin: 0 0 18px; padding: 15px 17px; border: 2px solid var(--danger-border); border-radius: 12px; color: var(--danger); background: color-mix(in srgb, var(--danger-wash) 11%, var(--surface)); font-size: 12px; font-weight: 700; line-height: 1.55; }
.run-banner strong { display: block; margin-bottom: 3px; font-size: 11px; letter-spacing: .08em; text-transform: uppercase; }
.run-summary { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 14px; padding: 14px 16px; border: 1px solid var(--line); border-radius: 12px; background: var(--surface); }
.run-status { color: var(--muted); font-size: 11px; }
.budget { min-width: 180px; display: grid; gap: 7px; }
.budget-label { display: flex; justify-content: space-between; gap: 12px; font-size: 10px; }
.budget-label span:last-child { color: var(--muted); font-variant-numeric: tabular-nums; }
.budget-track { height: 8px; overflow: hidden; border-radius: 999px; background: var(--surface-subtle); }
.budget-fill { height: 100%; border-radius: inherit; background: var(--good); transition: width .2s ease; }
.budget-fill.high { background: var(--budget-high); }
.budget-fill.exhausted { background: var(--budget-exhausted); }
.run-timeline { display: grid; gap: 10px; max-height: calc(100vh - 360px); min-height: 220px; overflow: auto; padding: 3px 2px 18px; }
.run-event { padding: 13px 15px; border: 1px solid var(--line); border-radius: 12px; background: var(--surface); }
.run-event-head { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 9px; margin-bottom: 7px; color: var(--muted); font-size: 10px; }
.run-event-body { white-space: pre-wrap; overflow-wrap: anywhere; font-size: 12px; line-height: 1.65; }
.run-event pre { max-height: 300px; overflow: auto; margin: 8px 0 0; padding: 11px; border-radius: 8px; background: var(--surface-subtle); font-size: 11px; white-space: pre-wrap; overflow-wrap: anywhere; }
.run-phase { margin: 12px 0 2px; padding: 8px 2px; border-bottom: 1px solid var(--line); color: var(--muted); font-size: 10px; font-weight: 750; letter-spacing: .12em; text-transform: uppercase; }
.run-question { margin-top: 9px; padding: 12px; border: 1px solid var(--line); border-radius: 10px; background: var(--surface-subtle); }
.run-question h3 { margin: 0 0 5px; font-size: 12px; }
.run-question p { margin: 0 0 9px; color: var(--muted); font-size: 11px; }
.run-question-option { display: flex; gap: 8px; padding: 6px 0; font-size: 11px; }
.run-question-option small { display: block; margin-top: 3px; color: var(--muted); }
.run-question-note { margin-top: 10px; color: var(--muted); font-size: 10px; line-height: 1.5; }
.nav-settings { width: 100%; margin-top: auto; }
.settings-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; }
.settings-card { min-width: 0; padding: 18px; border: 1px solid var(--line); border-radius: 14px; background: var(--surface); }
.settings-card h2 { margin: 0 0 12px; font-size: 13px; }
.settings-value { color: var(--ink); font-size: 12px; line-height: 1.6; overflow-wrap: anywhere; }
.settings-detail { margin-top: 7px; color: var(--muted); font-size: 10px; line-height: 1.55; }
.settings-detail code { color: var(--ink); }
.settings-status { display: inline-flex; align-items: center; gap: 8px; margin-top: 6px; font-size: 12px; font-weight: 650; }
.settings-status::before { width: 8px; height: 8px; border-radius: 50%; background: var(--warning); content: ""; }
.settings-status.ready::before { background: var(--good); }
.settings-help { margin-top: 22px; padding: 16px 18px; border: 1px solid var(--line); border-radius: 13px; background: var(--surface); }
.settings-help h2 { margin: 0 0 7px; font-size: 13px; }
.settings-help p { margin: 0; color: var(--muted); font-size: 11px; line-height: 1.65; }
.settings-help code { color: var(--ink); }
@media (max-width: 620px) { .view-header { align-items: flex-start; flex-direction: column; } .composer-footer { align-items: flex-start; flex-direction: column; } .composer-footer .primary { align-self: flex-end; } .timeline { max-height: calc(100vh - 325px); } }
@media (max-width: 620px) { .nav-settings { width: auto; align-self: flex-start; margin-top: 0; } .settings-grid { grid-template-columns: 1fr; } }
"#;

fn main() {
    let smoke_check = std::env::args().nth(1).as_deref() == Some("--smoke-check");
    let smoke_home = smoke_check.then(|| {
        std::env::temp_dir().join(format!("decepticon-ui-smoke-{}", uuid::Uuid::new_v4()))
    });
    let startup = work_server_binary()
        .and_then(|binary| {
            let home = if let Some(smoke_home) = &smoke_home {
                Ok(smoke_home.clone())
            } else {
                decepticon_home()
            }?;
            Ok((binary, home))
        })
        .and_then(|(binary, home)| WorkApi::new(binary, home).map_err(|error| error.to_string()));

    if smoke_check {
        let api = startup.unwrap_or_else(|error| fail(&error));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|_| fail("Could not start the local async runtime"));
        let result = runtime.block_on(async {
            let result = async {
                let works = api
                    .list_all_works()
                    .await
                    .map_err(|error| error.to_string())?;
                let intake_status = api
                    .intake_status()
                    .await
                    .map_err(|error| error.to_string())?;
                let first_request_id = uuid::Uuid::new_v4().to_string();
                let work = api
                    .create_work(
                        &first_request_id,
                        "Smoke check: assess the isolated local test lab.",
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                let provisioned = match api.provision_work(&work.id).await {
                    Ok(provisioned) => provisioned,
                    Err(error) if !intake_status.configured => {
                        if !error.to_string().contains("needs attention") {
                            return Err(format!(
                                "Provisioning was expected to be blocked by the unconfigured real service: {error}"
                            ));
                        }
                        let intent = api
                            .current_execution_intent_if_present(&work.id)
                            .await
                            .map_err(|error| error.to_string())?;
                        if intent.is_some() {
                            return Err("An unconfigured work unexpectedly has a current execution intent.".into());
                        }
                        return Ok::<_, String>((works.len(), intake_status.configured, false));
                    }
                    Err(error) => return Err(error.to_string()),
                };
                let turn_request_id = uuid::Uuid::new_v4().to_string();
                let sent = api
                    .send_intake_turn(
                        &provisioned.id,
                        &turn_request_id,
                        "Smoke check: keep activity within the local test lab.",
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                let turns = api
                    .intake_turns_after(&provisioned.id, 0)
                    .await
                    .map_err(|error| error.to_string())?;
                let round_tripped = turns.iter().any(|turn| {
                    turn.id == sent.id
                        && turn.request_id == turn_request_id
                        && turn.user_content
                            == "Smoke check: keep activity within the local test lab."
                });
                if !round_tripped {
                    return Err(
                        "The smoke intake turn was not returned by the timeline.".to_string()
                    );
                }
                let current_intent = api
                    .current_execution_intent_if_present(&provisioned.id)
                    .await
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>((works.len(), intake_status.configured, current_intent.is_some()))
            }
            .await;
            let mode = api.connection_mode().await;
            let cleanup = api.shutdown_spawned_service().await;
            (result, mode, cleanup)
        });
        if let Some(home) = &smoke_home {
            let _ = std::fs::remove_dir_all(home);
        }
        match result {
            (Ok((work_count, configured, intent_present)), mode, Ok(())) => {
                println!(
                    "Local work service smoke check passed ({}, {} pre-existing works; intake configured: {}; execution intent present: {}).",
                    connection_label(mode),
                    work_count,
                    configured,
                    intent_present,
                );
            }
            (Err(error), _, _) => fail(&error.to_string()),
            (_, _, Err(error)) => fail(&error.to_string()),
        }
        return;
    }

    let window = WindowBuilder::new()
        .with_title("Decepticon · Local Work")
        .with_inner_size(LogicalSize::new(1200.0, 780.0))
        .with_min_inner_size(LogicalSize::new(680.0, 520.0));
    let (focus_tx, _) = watch::channel(true);
    let focus_events = focus_tx.clone();
    let config = Config::new()
        .with_window(window)
        .with_custom_event_handler(move |event, _| {
            if let Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } = event
            {
                let _ = focus_events.send(*focused);
            }
        });
    dioxus::LaunchBuilder::desktop()
        .with_context(startup)
        .with_context(focus_tx)
        .with_cfg(config)
        .launch(App);
}

#[component]
fn App() -> Element {
    let startup = use_context::<Result<WorkApi, String>>();
    let focus_tx = use_context::<watch::Sender<bool>>();
    let poll_channels = use_hook(|| watch::channel(None::<IntakePollTarget>));
    let poll_target_tx = poll_channels.0.clone();
    let poll_target_rx = poll_channels.1.clone();
    provide_context(poll_target_tx.clone());
    let execution_poll_channels = use_hook(|| watch::channel(None::<ExecutionPollTarget>));
    let execution_poll_target_tx = execution_poll_channels.0.clone();
    let execution_poll_target_rx = execution_poll_channels.1.clone();
    provide_context(execution_poll_target_tx.clone());
    let mut state = use_signal(AppState::default);
    let mut screen = use_signal(|| Screen::Launcher);
    let mut first_draft = use_signal(String::new);
    let turn_draft = use_signal(String::new);
    let submitting = use_signal(|| false);

    let initial_startup = startup.clone();
    use_future(move || {
        let startup = initial_startup.clone();
        async move {
            state.write().begin_refresh();
            match startup {
                Ok(api) => {
                    let (works, intake_status) =
                        tokio::join!(api.list_all_works(), api.intake_status());
                    state
                        .write()
                        .set_connection_details(api.connection_details().await);
                    let mut errors = Vec::new();
                    match works {
                        Ok(works) => state.write().replace_works(works),
                        Err(error) => {
                            errors.push(format!("Saved work could not be loaded: {error}"))
                        }
                    }
                    match intake_status {
                        Ok(status) => state.write().set_intake_status(status),
                        Err(error) => {
                            errors.push(format!("Intake setup status could not be loaded: {error}"))
                        }
                    }
                    if !errors.is_empty() {
                        state.write().set_error(errors.join(" "));
                    }
                }
                Err(error) => state.write().set_error(error),
            }
        }
    });

    let execution_poll_api = startup.as_ref().ok().cloned();
    let execution_focus_rx = focus_tx.subscribe();
    use_future(move || {
        let poll_api = execution_poll_api.clone();
        let target_rx = execution_poll_target_rx.clone();
        let focus_rx = execution_focus_rx.clone();
        async move {
            let Some(api) = poll_api else {
                return;
            };
            let mut poll_updates = spawn_execution_poller(api, target_rx.clone(), focus_rx.clone());
            while let Some(update) = poll_updates.recv().await {
                let matches_view = state
                    .read()
                    .active_work
                    .as_ref()
                    .is_some_and(|work| work.id == update.work_id)
                    && state
                        .read()
                        .execution_intent
                        .as_ref()
                        .is_some_and(|intent| intent.id == update.intent_id);
                if !matches_view {
                    continue;
                }
                if let Some(error) = update.error {
                    state.write().execution_error = Some(error);
                } else {
                    state.write().execution_error = None;
                    state.write().merge_execution_page(
                        &update.intent_id,
                        decepticon_ui_api::ExecutionRunPage {
                            status: update.status,
                            events: update.events,
                            next_after: update.next_after,
                        },
                    );
                }
            }
        }
    });

    let poll_api = startup.as_ref().ok().cloned();
    let focus_rx = focus_tx.subscribe();
    use_future(move || {
        let poll_api = poll_api.clone();
        let target_rx = poll_target_rx.clone();
        let focus_rx = focus_rx.clone();
        async move {
            let Some(api) = poll_api else {
                return;
            };
            let mut poll_updates = spawn_intake_poller(api, target_rx.clone(), focus_rx.clone());
            while let Some(update) = poll_updates.recv().await {
                let active_id = state
                    .read()
                    .active_work
                    .as_ref()
                    .map(|work| work.id.clone());
                if active_id.as_deref() != Some(update.work_id.as_str()) {
                    continue;
                }
                if let Some(error) = update.error {
                    state.write().set_poll_error(Some(error));
                } else {
                    state.write().set_poll_error(None);
                    state.write().merge_timeline(update.turns);
                }
            }
        }
    });

    let connection = if state.read().error.is_some() && state.read().connection_mode.is_none() {
        "Unavailable"
    } else {
        connection_label(state.read().connection_mode)
    };
    let loading = state.read().loading;
    let work_count = state.read().works.len();
    let active_id = state
        .read()
        .active_work
        .as_ref()
        .map(|work| work.id.clone());
    let escape_poll_target_tx = poll_target_tx.clone();
    let escape_execution_poll_target_tx = execution_poll_target_tx.clone();

    rsx! {
        style { {APP_CSS} }
        div {
            class: "app-shell",
            onkeydown: move |event| {
                if event.key() != Key::Escape { return; }
                match screen() {
                    Screen::Launcher => return,
                    Screen::NewEngagement => {
                        first_draft.set(String::new());
                        screen.set(Screen::Launcher);
                    }
                    Screen::Work => {
                        let _ = escape_poll_target_tx.send(None);
                        let _ = escape_execution_poll_target_tx.send(None);
                        state.write().clear_active_work();
                        screen.set(Screen::Launcher);
                    }
                    Screen::Execution => {
                        let _ = escape_execution_poll_target_tx.send(None);
                        if let Some(work) = state.read().active_work.as_ref() {
                            let _ = escape_poll_target_tx.send(Some(IntakePollTarget {
                                work_id: work.id.clone(),
                                after_sequence: 0,
                            }));
                            screen.set(Screen::Work);
                        } else {
                            screen.set(Screen::Launcher);
                        }
                    }
                    Screen::Settings => screen.set(Screen::Launcher),
                }
                event.prevent_default();
            },
            aside { class: "sidebar", "aria-label": "Work navigation",
                div { class: "brand",
                    div { class: "brand-mark", "D" }
                    div {
                        div { class: "brand-name", "DECEPTICON" }
                        div { class: "brand-subtitle", "Local work console" }
                    }
                }
                button {
                    class: "primary nav-new",
                    onclick: {
                        let poll_target_tx = poll_target_tx.clone();
                        let execution_poll_target_tx = execution_poll_target_tx.clone();
                        move |_| {
                            let _ = poll_target_tx.send(None);
                            let _ = execution_poll_target_tx.send(None);
                            state.write().clear_active_work();
                            state.write().error = None;
                            screen.set(Screen::NewEngagement);
                        }
                    },
                    "+  New engagement"
                }
                section {
                    div { class: "section-label", "Saved work" }
                    div { class: "work-list",
                        for work in state.read().works.iter() {
                            button {
                                class: if active_id.as_deref() == Some(work.id.as_str()) { "work-item nav-work active" } else { "work-item nav-work" },
                                key: "{work.id}",
                                onclick: {
                                    let work_id = work.id.clone();
                                    let startup = startup.clone();
                                    let poll_target_tx = poll_target_tx.clone();
                                    let execution_poll_target_tx = execution_poll_target_tx.clone();
                                    move |_| open_work(work_id.clone(), startup.clone(), state, screen, poll_target_tx.clone(), execution_poll_target_tx.clone())
                                },
                                div { class: "work-title", "{work.title}" }
                                div { class: "work-meta",
                                    span { class: if work.state == "needs_attention" { "state-dot attention" } else { "state-dot" } }
                                    span { "{state_label(&work.state)}" }
                                }
                            }
                        }
                        if state.read().works.is_empty() && !loading {
                            p { class: "empty-sidebar", "Your saved work will appear here." }
                        }
                        if loading {
                            p { class: "empty-sidebar", "Loading saved work…" }
                        }
                    }
                }
                button {
                    class: "secondary nav-settings",
                    aria_current: if screen() == Screen::Settings { "page" } else { "false" },
                    onclick: {
                        let poll_target_tx = poll_target_tx.clone();
                        let execution_poll_target_tx = execution_poll_target_tx.clone();
                        move |_| {
                            let _ = poll_target_tx.send(None);
                            let _ = execution_poll_target_tx.send(None);
                            screen.set(Screen::Settings);
                        }
                    },
                    "Settings"
                }
                footer { class: "sidebar-footer",
                    div { class: "service-label", "Work service" }
                    div { class: "service-state",
                        span { class: if state.read().connection_mode.is_some() { "service-indicator ready" } else { "service-indicator" } }
                        span { "{connection}" }
                    }
                    div { class: "service-path", "{home_label()}" }
                }
            }
            main { class: "main",
                div { class: "topline",
                    span { "DECEPTICON OSS · DESKTOP" }
                    span { class: "local-tag", "Loopback only" }
                }
                if screen() == Screen::Launcher {
                    Launcher { state, connection, loading, work_count }
                } else if screen() == Screen::NewEngagement {
                    NewEngagement { state, first_draft, submitting, screen }
                } else if screen() == Screen::Work {
                    IntakeView { state, turn_draft, submitting, screen }
                } else if screen() == Screen::Execution {
                    ExecutionView { state, screen }
                } else {
                    SettingsView {
                        state,
                        home_path: home_label(),
                        home_source: home_source(),
                        connection: state.read().connection_details.clone(),
                        connection_summary: connection,
                    }
                }
            }
        }
    }
}

#[component]
fn Launcher(
    state: Signal<AppState>,
    connection: &'static str,
    loading: bool,
    work_count: usize,
) -> Element {
    rsx! {
        section { class: "hero", "aria-labelledby": "welcome-title",
            div { class: "eyebrow", "Local operations workspace" }
            h1 { id: "welcome-title", "Your work, in one quiet place." }
            p { class: "intro", "Review saved engagements and the state of the local work service. Desktop requests stay on this machine; configured provider traffic remains with the runtime." }
            if let Some(message) = state.read().error.as_ref() {
                div { class: "error", role: "alert", "{message}" }
            }
            div { class: "overview",
                div { class: "overview-card",
                    div { class: "card-label", "Saved engagements" }
                    div { class: "card-value", "{work_count}" }
                    div { class: "card-note", "Read from your local work service" }
                }
                div { class: "overview-card",
                    div { class: "card-label", "Service connection" }
                    div { class: "card-value", "{connection}" }
                    div { class: "card-note", "Private local connection; no remote endpoint" }
                }
            }
            section { class: "list-section", "aria-labelledby": "works-title",
                div { class: "list-heading",
                    h2 { id: "works-title", "Recent work" }
                    if loading {
                        span { class: "loading", span { class: "spinner" } "Refreshing" }
                    } else {
                        span { "{work_count} total" }
                    }
                }
                div { class: "list-body",
                    if state.read().works.is_empty() && !loading && state.read().error.is_none() {
                        div { class: "empty-state", "No saved engagements yet. Work created by this desktop client will be listed here." }
                    }
                    for work in state.read().works.iter() {
                        WorkCard { work: work.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn SettingsView(
    mut state: Signal<AppState>,
    home_path: String,
    home_source: String,
    connection: Option<ConnectionDetails>,
    connection_summary: &'static str,
) -> Element {
    let startup = use_context::<Result<WorkApi, String>>();
    let status_api = startup.as_ref().ok().cloned();
    use_future(move || {
        let status_api = status_api.clone();
        async move {
            let Some(api) = status_api else {
                state.write().settings_error =
                    Some("The local work service is unavailable.".into());
                return;
            };
            match api.intake_status().await {
                Ok(status) => {
                    state.write().settings_error = None;
                    state.write().set_intake_status(status);
                    state
                        .write()
                        .set_connection_details(api.connection_details().await);
                }
                Err(error) => state.write().settings_error = Some(error.to_string()),
            }
        }
    });

    let status = state.read().intake_status.clone();
    let error = state.read().settings_error.clone();
    let (connection_mode, endpoint) = settings_connection_display(&connection, connection_summary);

    rsx! {
        SettingsContent {
            home_path,
            home_source,
            connection_mode,
            endpoint,
            status,
            error,
        }
    }
}

fn settings_connection_display(
    connection: &Option<ConnectionDetails>,
    connection_summary: &'static str,
) -> (String, Option<String>) {
    let mode = connection
        .as_ref()
        .map(|details| connection_label(Some(details.mode)))
        .unwrap_or(connection_summary)
        .to_owned();
    let endpoint = connection.as_ref().map(|details| {
        if let Some(port) = details.port {
            format!("Loopback TCP port {port}")
        } else if let Some(endpoint) = details.endpoint.as_ref() {
            format!("Local socket or named pipe · {endpoint}")
        } else {
            "Local endpoint unavailable".to_owned()
        }
    });
    (mode, endpoint)
}

#[component]
fn SettingsContent(
    home_path: String,
    home_source: String,
    connection_mode: String,
    endpoint: Option<String>,
    status: Option<decepticon_ui_api::IntakeStatus>,
    error: Option<String>,
) -> Element {
    rsx! {
        section { class: "main-shell", "aria-labelledby": "settings-title",
            div { class: "view-header",
                div {
                    div { class: "eyebrow", "Local application" }
                    h1 { id: "settings-title", "Settings" }
                    p { "Review where local data is stored and whether the service is ready." }
                }
            }
            if let Some(message) = error.clone() {
                div { class: "error", role: "alert", "{message}" }
            }
            div { class: "settings-grid",
                article { class: "settings-card",
                    h2 { "Decepticon home" }
                    div { class: "settings-value", "{home_path}" }
                    p { class: "settings-detail", "Resolved from {home_source}. Work data remains in this local directory." }
                }
                article { class: "settings-card",
                    h2 { "Work service connection" }
                    div { class: "settings-status ready", "{connection_mode}" }
                    p { class: "settings-detail",
                        if let Some(endpoint) = endpoint {
                            "{endpoint}"
                        } else {
                            "The service connection has not been established yet."
                        }
                    }
                }
                article { class: "settings-card",
                    h2 { "Model and provider status" }
                    match status {
                        Some(status) if status.configured => rsx! {
                            div { class: "settings-status ready", "Configured" }
                            p { class: "settings-detail", "The local service reports that an intake model is available. Provider credentials are not shown here." }
                        },
                        Some(_) => rsx! {
                            div { class: "settings-status", "Not configured" }
                            p { class: "settings-detail", "The local service does not have a model configured for intake." }
                        },
                        None if error.is_some() => rsx! {
                            div { class: "settings-status", "Status unavailable" }
                            p { class: "settings-detail", "Check the work service connection and revisit Settings to refresh this status." }
                        },
                        None => rsx! {
                            div { class: "settings-status", "Checking…" }
                        },
                    }
                }
            }
            div { class: "settings-help",
                h2 { "Change model configuration" }
                p { "The local work service does not expose a configuration write route. Run " code { "decepticon onboard" } " in a terminal to configure a provider, model, and credentials. This screen does not read or display API keys." }
            }
        }
    }
}

#[component]
fn WorkCard(work: Work) -> Element {
    let attention = work.state == "needs_attention";
    rsx! {
        article { class: "work-card",
            div { style: "min-width: 0",
                div { class: "work-card-title", "{work.title}" }
                div { class: "work-card-id", "{work.id}" }
            }
            span { class: if attention { "badge attention" } else { "badge" }, "{state_label(&work.state)}" }
        }
    }
}

#[component]
fn NewEngagement(
    mut state: Signal<AppState>,
    mut first_draft: Signal<String>,
    mut submitting: Signal<bool>,
    mut screen: Signal<Screen>,
) -> Element {
    let startup = use_context::<Result<WorkApi, String>>();
    let poll_target_tx = use_context::<watch::Sender<Option<IntakePollTarget>>>();
    let execution_poll_target_tx = use_context::<watch::Sender<Option<ExecutionPollTarget>>>();
    use_hook(|| {
        state.write().intake_status = None;
    });
    let status_api = startup.as_ref().ok().cloned();
    use_future(move || {
        let status_api = status_api.clone();
        async move {
            match status_api {
                Some(api) => match api.intake_status().await {
                    Ok(status) => {
                        state.write().error = None;
                        state.write().set_intake_status(status);
                    }
                    Err(error) => state.write().set_error(error.to_string()),
                },
                None => {}
            }
        }
    });
    let intake_status = state.read().intake_status.clone();
    let error = state.read().error.clone();
    let api = startup.as_ref().ok().cloned();
    rsx! {
        section { class: "main-shell", "aria-labelledby": "new-title",
            div { class: "view-header",
                div {
                    div { class: "eyebrow", "New engagement" }
                    h1 { id: "new-title", "Start with the scope." }
                    p { "Describe the authorized environment and what you want to assess." }
                }
                button { class: "secondary", onclick: move |_| screen.set(Screen::Launcher), "Back to work list" }
            }
            if let Some(message) = error.clone() {
                div { class: "error", role: "alert", "{message}" }
            }
            match intake_status {
                None => rsx! {
                    div { class: "empty-state", role: "status",
                        if error.is_some() {
                            "The local engine setup could not be checked. Check the service connection, then return to this screen to try again."
                        } else {
                            span { class: "loading", span { class: "spinner" } "Checking local engine setup…" }
                        }
                    }
                },
                Some(status) if !status.configured => rsx! {
                    div { class: "setup-empty", role: "status",
                        div { class: "setup-icon", "!" }
                        h2 { "The intake engine is not configured yet" }
                        p { "The local work service has no configured intake model. Run " code { "decepticon onboard" } " in a terminal, then return here." }
                    }
                },
                Some(_) => rsx! {
                    form {
                        class: "composer-card",
                        onsubmit: {
                            let api = api.clone();
                            let poll_target_tx = poll_target_tx.clone();
                            let execution_poll_target_tx = execution_poll_target_tx.clone();
                            move |event: FormEvent| {
                                event.prevent_default();
                                submit_new_engagement(
                                    state,
                                    first_draft,
                                    submitting,
                                    screen,
                                    api.clone(),
                                    poll_target_tx.clone(),
                                    execution_poll_target_tx.clone(),
                                );
                            }
                        },
                        label { class: "composer-label", r#for: "first-message", "First message" }
                        textarea {
                            id: "first-message",
                            aria_label: "First engagement message",
                            class: "text-input",
                            autofocus: true,
                            placeholder: "Describe the authorized scope, constraints, and assessment goal…",
                            value: "{first_draft}",
                            oninput: move |event| first_draft.set(event.value()),
                            onkeydown: {
                                let api = api.clone();
                                let poll_target_tx = poll_target_tx.clone();
                                let execution_poll_target_tx = execution_poll_target_tx.clone();
                                move |event: KeyboardEvent| {
                                    if event.key() == Key::Enter
                                        && !event.is_composing()
                                        && !event.modifiers().contains(Modifiers::SHIFT)
                                    {
                                        event.prevent_default();
                                        submit_new_engagement(
                                            state,
                                            first_draft,
                                            submitting,
                                            screen,
                                            api.clone(),
                                            poll_target_tx.clone(),
                                            execution_poll_target_tx.clone(),
                                        );
                                    }
                                }
                            },
                        }
                        div { class: "composer-footer",
                            span { class: "composer-hint", "Enter submits · Shift+Enter adds a line. Be specific about authorized scope." }
                            button { class: "primary", r#type: "submit", disabled: submitting() || first_draft().trim().is_empty(),
                                if submitting() { span { class: "spinner" } "Starting…" } else { "Create engagement" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn submit_new_engagement(
    mut state: Signal<AppState>,
    mut first_draft: Signal<String>,
    mut submitting: Signal<bool>,
    mut screen: Signal<Screen>,
    api: Option<WorkApi>,
    poll_target_tx: watch::Sender<Option<IntakePollTarget>>,
    execution_poll_target_tx: watch::Sender<Option<ExecutionPollTarget>>,
) {
    let content = first_draft().trim().to_owned();
    if content.is_empty() || submitting() {
        return;
    }
    let Some(api) = api else {
        state
            .write()
            .set_error("The local work service is unavailable.");
        return;
    };
    submitting.set(true);
    state.write().error = None;
    spawn(async move {
        let request_id = uuid::Uuid::new_v4().to_string();
        match api.create_work(&request_id, &content).await {
            Ok(created) => {
                state.write().upsert_work(created.clone());
                match api.provision_work(&created.id).await {
                    Ok(provisioned) => {
                        state.write().upsert_work(provisioned.clone());
                        state.write().clear_active_work();
                        let _ = state.write().select_work(&provisioned.id);
                        match api.first_message(&provisioned.id).await {
                            Ok(first) => state.write().set_first_message(Some(first)),
                            Err(error) => state.write().set_poll_error(Some(error.to_string())),
                        }
                        match api
                            .current_execution_intent_if_present(&provisioned.id)
                            .await
                        {
                            Ok(intent) => state.write().set_execution_intent(intent),
                            Err(error) => state.write().execution_error = Some(error.to_string()),
                        }
                        let _ = execution_poll_target_tx.send(None);
                        let _ = poll_target_tx.send(Some(IntakePollTarget {
                            work_id: provisioned.id,
                            after_sequence: 0,
                        }));
                        first_draft.set(String::new());
                        screen.set(Screen::Work);
                    }
                    Err(error) => state.write().set_error(format!(
                        "The engagement was created, but provisioning failed: {error}"
                    )),
                }
            }
            Err(error) => state.write().set_error(error.to_string()),
        }
        submitting.set(false);
    });
}

#[component]
fn IntakeView(
    mut state: Signal<AppState>,
    mut turn_draft: Signal<String>,
    mut submitting: Signal<bool>,
    mut screen: Signal<Screen>,
) -> Element {
    let startup = use_context::<Result<WorkApi, String>>();
    let poll_target_tx = use_context::<watch::Sender<Option<IntakePollTarget>>>();
    let execution_poll_target_tx = use_context::<watch::Sender<Option<ExecutionPollTarget>>>();
    let active = state.read().active_work.clone();
    let execution_intent = state.read().execution_intent.clone().filter(|intent| {
        active
            .as_ref()
            .is_some_and(|work| work.id == intent.work_id)
    });
    let first_message = state.read().first_message.clone();
    let timeline = state.read().timeline.clone();
    let poll_error = state.read().poll_error.clone();
    let execution_error = state.read().execution_error.clone();
    let error = state.read().error.clone();
    let work_title = active
        .as_ref()
        .map(|work| work.title.as_str())
        .unwrap_or("Work unavailable");
    let api = startup.as_ref().ok().cloned();
    let can_submit = active.is_some() && !submitting() && !turn_draft().trim().is_empty();
    rsx! {
        section { class: "main-shell", "aria-labelledby": "work-title",
            div { class: "view-header",
                div {
                    div { class: "eyebrow", "Engagement · Intake" }
                    h1 { id: "work-title", class: "detail-title", "{work_title}" }
                    p { "Local intake timeline" }
                }
                div { class: "view-actions",
                    if let Some(intent) = execution_intent.clone() {
                        button {
                            class: "secondary",
                            onclick: {
                                let intent_id = intent.id.clone();
                                let work_id = intent.work_id.clone();
                                let intake_poll_target_tx = poll_target_tx.clone();
                                let execution_poll_target_tx = execution_poll_target_tx.clone();
                                move |_| {
                                    let _ = intake_poll_target_tx.send(None);
                                    let after_sequence = state.read().execution_cursor(&intent_id);
                                    let _ = execution_poll_target_tx.send(Some(ExecutionPollTarget {
                                        work_id: work_id.clone(),
                                        intent_id: intent_id.clone(),
                                        after_sequence,
                                    }));
                                    screen.set(Screen::Execution);
                                }
                            },
                            "Execution view"
                        }
                    } else {
                        span { class: "badge", "No run yet" }
                    }
                    button {
                        class: "secondary",
                        onclick: {
                            let poll_target_tx = poll_target_tx.clone();
                            let execution_poll_target_tx = execution_poll_target_tx.clone();
                            move |_| {
                            let _ = poll_target_tx.send(None);
                            let _ = execution_poll_target_tx.send(None);
                            state.write().clear_active_work();
                            screen.set(Screen::Launcher);
                            }
                        },
                        "Back to work list"
                    }
                }
            }
            if let Some(message) = error {
                div { class: "error", role: "alert", "{message}" }
            }
            if let Some(message) = execution_error {
                div { class: "error", role: "status", "Execution status could not be loaded: {message}" }
            }
            div { class: "chat-layout",
                form {
                    class: "chat-composer",
                    onsubmit: {
                        let api = api.clone();
                        move |event: FormEvent| {
                            event.prevent_default();
                            submit_intake_turn(state, turn_draft, submitting, api.clone());
                        }
                    },
                    textarea {
                        aria_label: "Intake message",
                        class: "chat-input",
                        autofocus: true,
                        placeholder: "Add an intake message…",
                        value: "{turn_draft}",
                        oninput: move |event| turn_draft.set(event.value()),
                        onkeydown: {
                            let api = api.clone();
                            move |event: KeyboardEvent| {
                                if event.key() == Key::Enter
                                    && !event.is_composing()
                                    && !event.modifiers().contains(Modifiers::SHIFT)
                                {
                                    event.prevent_default();
                                    submit_intake_turn(state, turn_draft, submitting, api.clone());
                                }
                            }
                        },
                    }
                    div { class: "chat-footer",
                        if let Some(message) = poll_error.clone() {
                            span { class: "poll-note error-text", role: "status", "{message}" }
                        } else {
                            span { class: "poll-note", "Pending turns remain visible; the OSS work service does not yet answer them." }
                        }
                        button { class: "primary", r#type: "submit", disabled: !can_submit,
                            if submitting() { span { class: "spinner" } "Saving…" } else { "Send message" }
                        }
                    }
                }
                div {
                    class: "timeline",
                    role: "log",
                    aria_label: "Intake timeline",
                    aria_live: "polite",
                    aria_relevant: "additions text",
                    tabindex: "0",
                    if let Some(first) = first_message.clone() {
                        MessageBubble { kind: "user", label: "You · initial message", content: first.content, waiting: false }
                    }
                    for turn in timeline.iter() {
                        IntakeTurnView { turn: turn.clone() }
                    }
                    if first_message.is_none() && timeline.is_empty() && poll_error.is_none() {
                        div { class: "timeline-empty", "This engagement has no saved intake turns yet. Add a message below to continue." }
                    }
                }
            }
        }
    }
}

fn submit_intake_turn(
    mut state: Signal<AppState>,
    mut turn_draft: Signal<String>,
    mut submitting: Signal<bool>,
    api: Option<WorkApi>,
) {
    let content = turn_draft().trim().to_owned();
    if content.is_empty() || submitting() {
        return;
    }
    let Some(work_id) = state
        .read()
        .active_work
        .as_ref()
        .map(|work| work.id.clone())
    else {
        state
            .write()
            .set_poll_error(Some("Open an engagement before sending a message.".into()));
        return;
    };
    let Some(api) = api else {
        state
            .write()
            .set_poll_error(Some("The local work service is unavailable.".into()));
        return;
    };
    submitting.set(true);
    spawn(async move {
        let request_id = uuid::Uuid::new_v4().to_string();
        match api.send_intake_turn(&work_id, &request_id, &content).await {
            Ok(turn) => {
                state.write().merge_timeline(vec![turn]);
                state.write().set_poll_error(None);
                turn_draft.set(String::new());
            }
            Err(error) => state.write().set_poll_error(Some(error.to_string())),
        }
        submitting.set(false);
    });
}

#[component]
fn IntakeTurnView(turn: IntakeTurn) -> Element {
    let assistant = turn.assistant_content.clone();
    rsx! {
        div { class: "turn-group", key: "{turn.sequence}",
            MessageBubble { kind: "user", label: "You", content: turn.user_content, waiting: false }
            if let Some(content) = assistant {
                MessageBubble { kind: "assistant", label: "Engine", content, waiting: false }
            } else {
                MessageBubble {
                    kind: "assistant",
                    label: "Engine",
                    content: "Waiting on engine: no reply is available yet. The OSS work service may leave this turn pending.".to_owned(),
                    waiting: true,
                }
            }
        }
    }
}

#[component]
fn MessageBubble(
    kind: &'static str,
    label: &'static str,
    content: String,
    waiting: bool,
) -> Element {
    rsx! {
        div { class: if kind == "user" { "message-row user" } else { "message-row assistant" },
            span { class: "message-label", "{label}" }
            div { class: if waiting { "waiting-bubble" } else { "bubble" }, "{content}" }
        }
    }
}

#[component]
fn ExecutionView(mut state: Signal<AppState>, mut screen: Signal<Screen>) -> Element {
    let intake_poll_target_tx = use_context::<watch::Sender<Option<IntakePollTarget>>>();
    let execution_poll_target_tx = use_context::<watch::Sender<Option<ExecutionPollTarget>>>();
    let active = state.read().active_work.clone();
    let intent = state.read().execution_intent.clone();
    let execution = state.read().execution.clone();
    let error = state.read().execution_error.clone();
    let status_text = execution
        .status
        .as_deref()
        .unwrap_or("waiting for first status")
        .to_owned();
    let title = active
        .as_ref()
        .map(|work| work.title.as_str())
        .unwrap_or("Work unavailable");
    let gate = blocking_gate_reason(&execution.status, &execution.events);
    let latest_budget = execution.events.iter().rev().find_map(|event| {
        matches!(&event.content, ExecutionContent::Budget(_))
            .then(|| event.content.fields().cloned())
            .flatten()
    });

    rsx! {
        section { class: "main-shell", "aria-labelledby": "execution-title",
            div { class: "view-header",
                div {
                    div { class: "eyebrow", "Engagement · Execution" }
                    h1 { id: "execution-title", class: "detail-title", "{title}" }
                    p { "Read-only view of the local execution record." }
                }
                div { class: "view-actions",
                    button {
                        class: "secondary",
                        onclick: {
                            let work_id = active.as_ref().map(|work| work.id.clone());
                            let execution_poll_target_tx = execution_poll_target_tx.clone();
                            let intake_poll_target_tx = intake_poll_target_tx.clone();
                            move |_| {
                                let _ = execution_poll_target_tx.send(None);
                                if let Some(work_id) = work_id.clone() {
                                    let _ = intake_poll_target_tx.send(Some(IntakePollTarget {
                                        work_id,
                                        // Re-read the full timeline so the poller can
                                        // rediscover pending turns after being paused.
                                        after_sequence: 0,
                                    }));
                                }
                                screen.set(Screen::Work);
                            }
                        },
                        "Back to intake"
                    }
                    button {
                        class: "secondary",
                        onclick: {
                            let execution_poll_target_tx = execution_poll_target_tx.clone();
                            let intake_poll_target_tx = intake_poll_target_tx.clone();
                            move |_| {
                            let _ = execution_poll_target_tx.send(None);
                            let _ = intake_poll_target_tx.send(None);
                            state.write().clear_active_work();
                            screen.set(Screen::Launcher);
                            }
                        },
                        "Back to work list"
                    }
                }
            }
            if let Some(message) = gate {
                div { class: "run-banner", role: "alert", aria_live: "assertive",
                    strong { "Operator authorization required" }
                    "{message}"
                }
            }
            if let Some(message) = error.clone() {
                div { class: "error", role: "alert", "{message}" }
            }
            if let Some(fields) = latest_budget {
                BudgetBar { fields }
            }
            if let Some(intent) = intent {
                div { class: "run-summary",
                    div {
                        div { class: "card-label", "Execution intent" }
                        div { class: "work-card-id", "{intent.id}" }
                    }
                    span { class: "run-status", "Run status · {status_text}" }
                }
                div { class: "run-timeline", role: "log", "aria-live": "polite",
                    if execution.events.is_empty() && error.is_none() {
                        div { class: "empty-state", "No execution events have been recorded for this intent yet." }
                    }
                    for event in execution.events.iter() {
                        ExecutionEventView { event: event.clone() }
                    }
                }
            } else {
                div { class: "empty-state", role: "status", "No execution intent is attached to this work yet. The run view will be available once the local service creates one." }
            }
        }
    }
}

#[component]
fn BudgetBar(fields: ExecutionContentFields) -> Element {
    let spent = display_value(fields.spent_usd.as_ref());
    let cap = display_value(fields.cap_usd.as_ref());
    let percentage = numeric_value(fields.used_pct.as_ref()).unwrap_or_else(|| {
        let spent = numeric_value(fields.spent_usd.as_ref());
        let cap = numeric_value(fields.cap_usd.as_ref());
        match (spent, cap) {
            (Some(spent), Some(cap)) if cap > 0.0 => spent / cap * 100.0,
            _ => 0.0,
        }
    });
    let bounded = percentage.clamp(0.0, 100.0);
    let exhausted = fields.exhausted.unwrap_or(false);
    let class = if exhausted {
        "budget-fill exhausted"
    } else if percentage >= 80.0 {
        "budget-fill high"
    } else {
        "budget-fill"
    };
    rsx! {
        div { class: "run-summary", role: "group", aria_label: "Execution budget",
            div { class: "budget",
                div { class: "budget-label",
                    strong { if exhausted { "Budget exhausted" } else { "Budget used" } }
                    span { "${spent} / ${cap} · {percentage:.0}%" }
                }
                div { class: "budget-track", role: "progressbar", aria_label: "Budget used", aria_valuemin: "0", aria_valuemax: "100", aria_valuenow: "{bounded:.0}",
                    div { class: "{class}", style: "width: {bounded:.1}%" }
                }
            }
        }
    }
}

#[component]
fn ExecutionEventView(event: decepticon_ui_api::ExecutionEvent) -> Element {
    let content_type = event.content.content_type().to_owned();
    let fields = event.content.fields().cloned();
    let phase = fields
        .as_ref()
        .and_then(|fields| fields.phase.clone())
        .filter(|_| content_type == "phase");
    if content_type == "phase" {
        let phase_label = phase.unwrap_or_else(|| "Execution phase".into());
        return rsx! { div { class: "run-phase", "{phase_label}" } };
    }
    let is_tool_call = matches!(event.content, ExecutionContent::ToolCall(_));
    let is_question = matches!(event.content, ExecutionContent::AskUserQuestion(_));
    let is_budget = matches!(event.content, ExecutionContent::Budget(_));
    let tool_name = fields
        .as_ref()
        .and_then(|fields| fields.tool_name.clone())
        .unwrap_or_else(|| content_type.clone());
    let content = content_text(&event.content);
    rsx! {
        article { class: "run-event", key: "{event.sequence}",
            div { class: "run-event-head",
                span { "Event {event.sequence} · {content_type}" }
                if let Some(agent) = fields.as_ref().and_then(|fields| fields.agent.as_ref()) {
                    span { "Agent · {agent}" }
                }
            }
            if is_tool_call {
                details {
                    summary { "Tool call · {tool_name}" }
                    if let Some(fields) = fields {
                        if let Some(arguments) = fields.tool_args {
                            pre { "{display_value(Some(&arguments))}" }
                        }
                        if let Some(content) = fields.content {
                            div { class: "run-event-body", "{content}" }
                        }
                    }
                }
            } else if is_question {
                if let Some(fields) = fields {
                    if let Some(questions) = fields.questions {
                        for question in questions {
                            ExecutionQuestionForm { question }
                        }
                    }
                }
            } else if !is_budget {
                div { class: "run-event-body", "{content}" }
                if let Some(fields) = fields {
                    if let Some(arguments) = fields.tool_args {
                        details {
                            summary { "Tool arguments · {tool_name}" }
                            pre { "{display_value(Some(&arguments))}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ExecutionQuestionForm(question: ExecutionQuestion) -> Element {
    let input_type = if question.multi_select {
        "checkbox"
    } else {
        "radio"
    };
    rsx! {
        section { class: "run-question", aria_label: "Operator question",
            div { class: "card-label", "{question.header}" }
            h3 { "{question.question}" }
            fieldset { disabled: true, style: "border: 0; margin: 0; padding: 0;",
                for (index, option) in question.options.iter().enumerate() {
                    label { class: "run-question-option", key: "{question.id}-{index}",
                        input { r#type: "{input_type}", name: "{question.id}" }
                        span {
                            "{option.label}"
                            if !option.description.is_empty() {
                                small { "{option.description}" }
                            }
                        }
                    }
                }
                if question.allow_other {
                    label { class: "run-question-option",
                        input { r#type: "{input_type}", name: "{question.id}-other" }
                        span { "Other" }
                    }
                    textarea { class: "chat-input", aria_label: "Other answer", disabled: true, placeholder: "Enter another answer…" }
                }
            }
            p { class: "run-question-note", "The local work service has no answer endpoint yet. This question form is read-only." }
        }
    }
}

fn content_text(content: &ExecutionContent) -> String {
    if let Some(fields) = content.fields() {
        if let Some(text) = &fields.content {
            return text.clone();
        }
        if let Some(detail) = &fields.detail {
            return detail.clone();
        }
        if let Some(status) = &fields.status {
            return status.clone();
        }
        return fields
            .additional
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("No text content was recorded for this event.")
            .to_owned();
    }
    if let ExecutionContent::Unknown { fields, .. } = content {
        return fields
            .get("content")
            .or_else(|| fields.get("text"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                serde_json::to_string_pretty(fields)
                    .unwrap_or_else(|_| "Unknown event payload".into())
            });
    }
    "Unknown event payload".into()
}

fn numeric_value(value: Option<&serde_json::Value>) -> Option<f64> {
    value.and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
    })
}

fn display_value(value: Option<&serde_json::Value>) -> String {
    value
        .map(|value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "—".into())
}

fn blocking_gate_reason(
    status: &Option<String>,
    events: &[decepticon_ui_api::ExecutionEvent],
) -> Option<String> {
    if status.as_deref().is_some_and(is_gate_signal) {
        return Some("The run is waiting on an authorization or scope confirmation gate. Review the engagement authorization before any further execution.".into());
    }
    for event in events.iter().rev() {
        let content = &event.content;
        if is_gate_signal(&event.kind) || is_gate_signal(content.content_type()) {
            return Some("The run is waiting on an authorization or scope confirmation gate. Review the engagement authorization before any further execution.".into());
        }
        if let Some(fields) = content.fields() {
            let checks = [
                fields.status.as_deref(),
                fields.kind.as_deref(),
                fields.code.as_deref(),
                fields.detail.as_deref(),
                fields.content.as_deref(),
            ];
            if checks.into_iter().flatten().any(is_gate_signal)
                || fields
                    .additional
                    .iter()
                    .any(|(key, value)| gate_key_true(key, value) || gate_value_signal(key, value))
            {
                return Some(fields.detail.clone().filter(|detail| is_gate_signal(detail)).unwrap_or_else(|| "The run is waiting on an authorization or scope confirmation gate. Review the engagement authorization before any further execution.".into()));
            }
        }
        if let ExecutionContent::Unknown { fields, .. } = content
            && fields
                .iter()
                .any(|(key, value)| gate_key_true(key, value) || gate_value_signal(key, value))
        {
            return Some("The run is waiting on an authorization or scope confirmation gate. Review the engagement authorization before any further execution.".into());
        }
    }
    None
}

fn gate_key_true(key: &str, value: &serde_json::Value) -> bool {
    let normalized = normalize_gate_text(key);
    value.as_bool() == Some(true)
        && ((normalized.contains("authorization")
            && (normalized.contains("pending") || normalized.contains("required")))
            || (normalized.contains("roe")
                && (normalized.contains("pending") || normalized.contains("approval")))
            || (normalized.contains("target") && normalized.contains("confirm"))
            || (normalized.contains("scope") && normalized.contains("confirm")))
}

fn gate_value_signal(key: &str, value: &serde_json::Value) -> bool {
    value.as_str().is_some_and(|text| {
        is_gate_signal(text) || (is_gate_signal(key) && text.eq_ignore_ascii_case("pending"))
    })
}

fn is_gate_signal(text: &str) -> bool {
    let normalized = normalize_gate_text(text);
    (normalized.contains("authorization")
        && (normalized.contains("pending")
            || normalized.contains("awaiting")
            || normalized.contains("required")))
        || (normalized.contains("roe")
            && (normalized.contains("pending")
                || normalized.contains("awaiting")
                || normalized.contains("confirm")
                || normalized.contains("approval")
                || normalized.contains("required")))
        || ((normalized.contains("target") || normalized.contains("scope"))
            && normalized.contains("confirm")
            && (normalized.contains("pending")
                || normalized.contains("awaiting")
                || normalized.contains("required")))
}

fn normalize_gate_text(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn open_work(
    work_id: String,
    startup: Result<WorkApi, String>,
    mut state: Signal<AppState>,
    mut screen: Signal<Screen>,
    poll_target_tx: watch::Sender<Option<IntakePollTarget>>,
    execution_poll_target_tx: watch::Sender<Option<ExecutionPollTarget>>,
) {
    if !state.write().select_work(&work_id) {
        return;
    }
    state.write().set_first_message(None);
    state.write().set_poll_error(None);
    state.write().execution_error = None;
    let _ = execution_poll_target_tx.send(None);
    let _ = poll_target_tx.send(Some(IntakePollTarget {
        work_id: work_id.clone(),
        after_sequence: 0,
    }));
    screen.set(Screen::Work);
    if let Ok(api) = startup {
        spawn(async move {
            match api.first_message(&work_id).await {
                Ok(first) => state.write().set_first_message(Some(first)),
                Err(error) => state.write().set_poll_error(Some(error.to_string())),
            }
            match api.current_execution_intent_if_present(&work_id).await {
                Ok(intent) => state.write().set_execution_intent(intent),
                Err(error) => state.write().execution_error = Some(error.to_string()),
            }
        });
    }
}

fn state_label(state: &str) -> &str {
    match state {
        "provisioning" => "Provisioning",
        "interviewing" => "Interviewing",
        "needs_attention" => "Needs attention",
        other => other,
    }
}

fn connection_label(mode: Option<ConnectionMode>) -> &'static str {
    match mode {
        Some(ConnectionMode::Attached) => "Attached",
        Some(ConnectionMode::Spawned) => "Started here",
        None => "Connecting",
    }
}

fn home_label() -> String {
    std::env::var_os("DECEPTICON_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".decepticon")))
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "Decepticon home unavailable".into())
}

fn home_source() -> String {
    if std::env::var_os("DECEPTICON_HOME").is_some() {
        "DECEPTICON_HOME environment variable".into()
    } else {
        "the ~/.decepticon default".into()
    }
}

fn decepticon_home() -> Result<PathBuf, String> {
    let home = std::env::var_os("DECEPTICON_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".decepticon")))
        .ok_or_else(|| "Could not resolve the Decepticon home directory".to_string())?;
    if !home.is_absolute() {
        return Err("DECEPTICON_HOME must be an absolute path".into());
    }
    Ok(home)
}

fn work_server_binary() -> Result<PathBuf, String> {
    let file_name = if cfg!(windows) {
        "work_server.exe"
    } else {
        "work_server"
    };
    if cfg!(debug_assertions)
        && let Some(override_path) = std::env::var_os("DECEPTICON_DESKTOP_WORK_SERVER")
    {
        return canonical_binary(PathBuf::from(override_path));
    }

    let executable = std::env::current_exe()
        .map_err(|_| "Cannot locate the desktop application executable".to_string())?;
    let executable_dir = executable
        .parent()
        .ok_or_else(|| "Cannot locate the desktop application directory".to_string())?;
    let bundled = [
        executable_dir.join(file_name),
        executable_dir.join("resources").join(file_name),
        executable_dir.join("../Resources").join(file_name),
        executable_dir
            .join("../share/decepticon-ui")
            .join(file_name),
    ];
    for candidate in bundled {
        if candidate.is_file() {
            return canonical_binary(candidate);
        }
    }

    if cfg!(debug_assertions) {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repository = manifest
            .ancestors()
            .nth(4)
            .ok_or_else(|| "Cannot locate repository root from desktop manifest".to_string())?;
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repository.join("target"));
        for profile in ["debug", "release"] {
            let candidate = target.join(profile).join(file_name);
            if candidate.is_file() {
                return canonical_binary(candidate);
            }
        }
    }

    Err(format!(
        "work_server not found; build runtime/quantum-agent work_server or bundle {file_name}"
    ))
}

fn canonical_binary(path: PathBuf) -> Result<PathBuf, String> {
    if !path.is_file() {
        return Err(format!(
            "work_server binary not found at {}",
            path.display()
        ));
    }
    path.canonicalize()
        .map_err(|_| "Cannot resolve work_server binary".into())
}

fn fail(message: &str) -> ! {
    eprintln!("Decepticon desktop: {message}");
    process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[component]
    fn SettingsContentFixture() -> Element {
        let details = Some(ConnectionDetails {
            mode: ConnectionMode::Attached,
            port: None,
            endpoint: Some("/tmp/decepticon-work.sock".into()),
        });
        let (connection_mode, endpoint) = settings_connection_display(&details, "Connecting");
        rsx! {
            SettingsContent {
                home_path: "/tmp/decepticon-test-home".to_owned(),
                home_source: "DECEPTICON_HOME environment variable".to_owned(),
                connection_mode,
                endpoint,
                status: Some(decepticon_ui_api::IntakeStatus { configured: true }),
                error: None,
            }
        }
    }

    #[component]
    fn SettingsUnconfiguredFixture() -> Element {
        let details = Some(ConnectionDetails {
            mode: ConnectionMode::Spawned,
            port: Some(43127),
            endpoint: None,
        });
        let (connection_mode, endpoint) = settings_connection_display(&details, "Connecting");
        rsx! {
            SettingsContent {
                home_path: "/home/operator/.decepticon".to_owned(),
                home_source: "the ~/.decepticon default".to_owned(),
                connection_mode,
                endpoint,
                status: Some(decepticon_ui_api::IntakeStatus { configured: false }),
                error: None,
            }
        }
    }

    #[test]
    fn settings_content_renders_home_connection_and_intake_status() {
        let mut dom = VirtualDom::new(SettingsContentFixture);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);

        assert!(html.contains("/tmp/decepticon-test-home"));
        assert!(html.contains("DECEPTICON_HOME environment variable"));
        assert!(html.contains("Attached"));
        assert!(html.contains("/tmp/decepticon-work.sock"));
        assert!(html.contains("Configured"));
    }

    #[test]
    fn settings_content_renders_default_home_spawned_port_and_unconfigured_status() {
        let mut dom = VirtualDom::new(SettingsUnconfiguredFixture);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);

        assert!(html.contains("/home/operator/.decepticon"));
        assert!(html.contains("~/.decepticon default"));
        assert!(html.contains("Started here"));
        assert!(html.contains("Loopback TCP port 43127"));
        assert!(html.contains("Not configured"));
        assert!(html.contains("decepticon onboard"));
    }

    fn event(content: serde_json::Value) -> decepticon_ui_api::ExecutionEvent {
        serde_json::from_value(serde_json::json!({
            "sequence": 1,
            "kind": "observation",
            "created_at": "2026-12-30T00:00:00Z",
            "content": content
        }))
        .expect("execution event")
    }

    #[test]
    fn authorization_and_target_confirmation_signals_become_blocking_gates() {
        let roe_gate = event(serde_json::json!({
            "type": "status",
            "status": "awaiting_roe_approval"
        }));
        assert!(blocking_gate_reason(&Some("running".into()), &[roe_gate]).is_some());

        let target_gate = event(serde_json::json!({
            "type": "future_gate",
            "target_confirmation_pending": true
        }));
        assert!(blocking_gate_reason(&None, &[target_gate]).is_some());
    }

    #[test]
    fn ordinary_running_status_does_not_raise_a_gate() {
        let ordinary = event(serde_json::json!({
            "type": "status",
            "status": "running",
            "detail": "The operator reviewed the rules of engagement."
        }));
        assert!(blocking_gate_reason(&Some("running".into()), &[ordinary]).is_none());
    }
}
