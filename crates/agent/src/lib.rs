//! Decepticon OSS Rust runtime. Domain boundaries are grouped by feature.

pub mod agent;
pub mod api_auth;
pub mod artifact;
pub mod assistant_limits;
pub mod attack_lookup;
pub mod bash;
pub mod blue;
pub mod browser;
pub mod budget;
pub mod dc_v1;
pub mod engagement;
pub mod engagement_backend;
pub mod event_log;
pub mod evidence;
pub mod evidence_chain;
pub mod execution_graph;
pub mod filesystem;
pub mod hitl;
// Retain published Rust module paths while grouping tool-output safeguards.
#[path = "tool_output/injection_detector.rs"]
pub mod injection_detector;
pub mod kg_context;
pub(crate) mod llm_timeout;
#[cfg(any(unix, windows))]
pub mod local_attach;
// Keep existing public module paths while grouping model selection source.
#[path = "models/inventory.rs"]
pub mod model_inventory;
pub mod model_output;
pub mod model_override;
#[path = "models/provenance.rs"]
pub mod model_provenance;
#[path = "models/route.rs"]
pub mod model_route;
pub mod operator_api;
pub mod opplan;
#[cfg(unix)]
pub mod opscontrol;
pub mod orchestration;
pub mod planning;
#[path = "tool_output/prompt_injection_shield.rs"]
pub mod prompt_injection_shield;
pub(crate) mod proxy_key;
pub(crate) mod python_tool;
pub mod quantum_invocation;
pub mod references;
pub mod reporting;
pub mod research;
#[path = "models/catalog.rs"]
pub mod role_models;
pub mod roles;
pub mod run_controls;
pub mod runtime_bundles;
pub mod sandbox;
pub mod sandbox_notification;
pub mod sandbox_scanner;
pub mod search;
pub mod skill_audit;
pub mod skills;
pub mod slots;
pub mod steering;
pub mod step_budget;
pub mod subagent_transcript;
pub mod time_window;
pub(crate) mod tool_call_ids;
#[path = "tool_output/untrusted_output.rs"]
pub mod untrusted_output;
pub mod verification;
pub mod web;
pub mod work_intake;
pub(crate) mod work_quantum;
pub mod work_service;
pub mod work_store;
pub mod workflow;
pub mod workspace;

#[cfg(test)]
mod work_thread_inventory_tests;

pub use agent::{
    AgentBuild, build_agent, build_agent_with_kg, build_agent_with_ops, build_autohunt_agent,
    build_delegated_agent, build_delegated_agent_with_kg,
};
