//! Every component against the Ink client's output.

use decepticon_tui::components::activity::Activity;
use decepticon_tui::components::event_item::event_item;
use decepticon_tui::components::footer::{FooterView, SessionFooter, budget_line, runtime_line};
use decepticon_tui::components::messages::{self, error::error_message};
use decepticon_tui::components::plan::{objective_list, opplan_status};
use decepticon_tui::components::sessions::{coordinator_panel, session_group};
use decepticon_tui::components::transcript::{Pager, transcript_lines};
use decepticon_tui::components::{Look, banner};
use decepticon_tui::hooks::agent::{BudgetUsage, PendingTool, RunState, StreamStats};
use decepticon_tui::hooks::opplan::{Objective, Opplan};
use decepticon_tui::types::ScreenMode;
use decepticon_tui::ui::{BoxNode, Level, Node, column, draw};
use decepticon_tui::utils::group_events::{ToolGroup, format_tool_group};
use decepticon_tui::utils::markdown;
use serde_json::Value;

use crate::records::{event, events, runtime, session, text};

fn look(case: &Value, now: i64) -> Look {
    let screen = match case["look"]["screen"].as_str() {
        Some("transcript") => ScreenMode::Transcript,
        _ => ScreenMode::Prompt,
    };
    Look {
        screen,
        expanded: case["look"]["expanded"] == true,
        now,
        markdown: markdown::Options {
            columns: case["columns"].as_u64().map(|columns| columns as usize),
            styles: true,
            headings: true,
            tables: true,
            links: false,
            tmux: false,
        },
    }
}

fn run_state(props: &Value) -> RunState {
    match props["runState"].as_str() {
        Some("streaming") => RunState::Streaming,
        Some("connecting") => RunState::Connecting,
        Some("paused") => RunState::Paused,
        _ => RunState::Idle,
    }
}

fn budget(value: &Value) -> Option<BudgetUsage> {
    Some(BudgetUsage {
        spent: value["spent"].as_f64()?,
        cap: value["cap"].as_f64()?,
        pct: value["pct"].as_f64()?,
    })
}

fn objectives(value: &Value) -> Vec<Objective> {
    let items = value.as_array().expect("objectives");
    let objective = |item: &Value| Objective {
        id: text(&item["id"]),
        title: text(&item["title"]),
        phase: text(&item["phase"]),
        status: text(&item["status"]),
        ..Objective::default()
    };
    items.iter().map(objective).collect()
}

fn footer(props: &Value) -> BoxNode {
    let runtime = props["runtime"]
        .is_object()
        .then(|| runtime(&props["runtime"]));
    SessionFooter::default().node(&FooterView {
        assistant: props["assistantId"].as_str().expect("assistant"),
        active_agent: props["activeAgent"].as_str(),
        engagement: props["engagement"].as_str().expect("engagement"),
        model: props["model"].as_str().expect("model"),
        run_state: run_state(props),
        runtime: runtime.as_ref(),
        budget: budget(&props["budget"]),
    })
}

fn node(name: &str, props: &Value, look: &Look) -> Option<Node> {
    let columns = look.markdown.columns.expect("columns");
    Some(match name {
        "banner" => banner("v1").into(),
        "event" | "edit" | "unknown" => return event_item(&event(&props["event"]), look),
        "sessions" => {
            let look = Look {
                screen: ScreenMode::Transcript,
                ..*look
            };
            session_group(&session(&props["session"]), &events(props), &look).into()
        }
        "coordinator" => {
            let sessions: Vec<_> = props["sessions"]
                .as_array()
                .expect("sessions")
                .iter()
                .map(session)
                .collect();
            coordinator_panel(&sessions, &events(props), look)?.into()
        }
        "opplan" => opplan_status(&Opplan {
            engagement: String::new(),
            objectives: objectives(&props["opplan"]["objectives"]),
        })?
        .into(),
        "objectives" => objective_list(&objectives(&props["objectives"])).into(),
        "footer" => footer(props).into(),
        "runtime" => runtime_line(&runtime(&props["status"])).into(),
        "budget" => budget_line(budget(&props["usage"])?).into(),
        "streaming" => messages::ai(&text(&props["content"]), true, look).into(),
        "error" => error_message(&text(&props["content"]), false, look).into(),
        "pending" => messages::pending_tool(&PendingTool {
            name: text(&props["tool"]["name"]),
            args: props["tool"]["args"].as_object().expect("args").clone(),
        })
        .into(),
        "group" => {
            let count = |name: &str| props["group"][name].as_u64().expect("count") as usize;
            let summary = format_tool_group(&ToolGroup {
                id: String::new(),
                search_count: count("searchCount"),
                read_count: count("readCount"),
                timestamp: 0,
                event_ids: Vec::new(),
            });
            messages::tool_group(&summary, look).into()
        }
        "pager" => Pager::default()
            .node(&transcript_lines(&events(props), columns), 24)
            .into(),
        name => panic!("unknown component {name}"),
    })
}

fn recorded() -> Value {
    let path = std::env::var("COMPONENTS").unwrap_or_else(|_| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/components.json").into()
    });
    serde_json::from_str(&std::fs::read_to_string(path).expect("golden")).expect("cases")
}

#[test]
fn components_look_like_the_ink_client() {
    let recorded = recorded();
    let now = recorded["now"].as_i64().expect("now");
    let cases = recorded["cases"].as_array().expect("cases");
    let mut failed = Vec::new();
    for case in cases {
        let name = case["component"].as_str().expect("name");
        let columns = case["columns"].as_u64().expect("columns") as usize;
        let drawn = node(name, &case["props"], &look(case, now));
        let root = column().children(drawn);
        let output = draw(root, columns, Level::TrueColor).lines().join("\n");
        if output != case["output"].as_str().expect("output") {
            failed.push((case, output));
        }
    }
    let shortest = failed.iter().min_by_key(|(case, _)| case.to_string().len());
    if let Some((case, output)) = shortest {
        panic!(
            "{} of {} differ: {case}\n--- ink\n{:?}\n--- here\n{output:?}",
            failed.len(),
            cases.len(),
            case["output"].as_str().unwrap_or_default()
        );
    }
}

#[test]
fn activity_animates_like_the_ink_client() {
    let recorded = recorded();
    let now = recorded["now"].as_i64().expect("now");
    for case in recorded["activity"].as_array().expect("activity") {
        let props = &case["props"];
        let stats = props["streamStats"].as_object().map(|stats| StreamStats {
            start_time: stats["startTime"].as_i64().expect("start"),
            total_tokens: stats["totalTokens"].as_f64().expect("total"),
            ..StreamStats::default()
        });
        let mut activity = Activity::default();
        let assistant = props["assistantId"].as_str().unwrap_or("decepticon");
        for (tick, frame) in case["frames"]
            .as_array()
            .expect("frames")
            .iter()
            .enumerate()
        {
            let node = activity.node(run_state(props), assistant, stats, tick, now);
            let output = draw(node, 100, Level::TrueColor).lines().join("\n");
            assert_eq!(output, frame.as_str().expect("frame"), "{props} {tick}");
        }
    }
}
