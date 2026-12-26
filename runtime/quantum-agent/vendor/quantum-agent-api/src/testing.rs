use std::sync::Arc;
use std::time::Duration;

use quantum_agent::channels::Channel;
use quantum_agent::checkpoint::value::CVal;
use quantum_agent::constants::START;
use quantum_agent::graph::{CompileOpts, StateGraph, node_fn};
use serde_json::json;

use super::{CompileOverrides, GraphFactory};

pub fn counter<S: AsRef<str>>(names: &[S], sleep_ms: u64) -> GraphFactory {
    let names: Vec<String> = names.iter().map(|n| n.as_ref().to_string()).collect();
    Arc::new(move |ov: &CompileOverrides| {
        let mut g = StateGraph::new([("count", Channel::LastValue)]);
        let mut prev = START.to_string();
        for name in &names {
            g.add_node(
                name,
                node_fn(move |s, _ctx| async move {
                    if sleep_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                    }
                    let n = s.get("count").and_then(|v| v.value().as_i64()).unwrap_or(0);
                    Ok(vec![("count".to_string(), CVal::json(json!(n + 1)))])
                }),
            )?;
            g.add_edge(&prev, name)?;
            prev = name.clone();
        }
        g.compile(CompileOpts {
            interrupt_before: ov.interrupt_before.clone().unwrap_or_default(),
            interrupt_after: ov.interrupt_after.clone().unwrap_or_default(),
            ..Default::default()
        })
    })
}
