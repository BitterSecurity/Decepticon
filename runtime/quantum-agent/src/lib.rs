//! Decepticon OSS Rust runtime. Domain boundaries are grouped by feature.

pub mod ad;
pub mod agent;
pub mod api_auth;
pub mod artifact;
pub mod assistant_limits;
pub mod attack_lookup;
pub mod auth_inventory;
pub mod bash;
pub mod blue;
pub mod browser;
pub mod budget;
pub mod capabilities;
pub mod cli;
mod click;
pub mod cloud;
pub mod context_engineering;
pub mod contracts;
pub mod dc_v1;
pub mod diagnostics;
pub mod engagement;
pub mod engagement_backend;
pub mod engagement_docs;
pub mod event_log;
pub mod events;
pub mod evidence;
pub mod evidence_chain;
pub mod execution_graph;
pub mod filesystem;
pub mod hitl;
mod httpx;
pub mod injection_detector;
pub mod kg;
pub mod kg_context;
#[cfg(unix)]
pub mod litellm;
pub(crate) mod llm_timeout;
#[cfg(any(unix, windows))]
pub mod local_attach;
pub mod logging;
#[cfg(test)]
mod loopback;
pub mod mcp_registry;
pub mod model_catalog;
pub mod model_inventory;
pub mod model_output;
pub mod model_override;
pub mod model_preflight;
pub mod model_provenance;
pub mod model_provider;
pub mod model_route;
pub mod operator_api;
pub mod opplan;
#[cfg(unix)]
pub mod opscontrol;
pub mod orchestration;
pub mod output_bounds;
pub mod planning;
pub mod prompt_injection_shield;
pub mod provision_roe;
pub mod proxy;
pub(crate) mod proxy_key;
pub mod pydantic;
pub(crate) mod python_call;
pub(crate) mod python_file;
pub(crate) mod python_json;
pub(crate) mod python_object;
pub(crate) mod python_pattern;
pub(crate) mod python_text;
pub(crate) mod python_tool;
pub(crate) mod python_url;
mod python_urllib;
pub(crate) mod python_value;
mod python_yaml;
pub mod quantum_invocation;
#[cfg(unix)]
pub mod rea_service;
pub mod references;
pub mod reporting;
pub mod research;
pub mod reversing;
pub mod roe;
pub mod role_models;
pub mod roles;
pub mod run_controls;
pub mod runtime;
pub mod runtime_bundles;
pub mod sandbox;
#[cfg(target_os = "linux")]
pub mod sandbox_browser;
pub mod sandbox_notification;
pub mod sandbox_scanner;
#[cfg(target_os = "linux")]
pub mod sandbox_server;
pub mod scan_resume;
pub mod search;
pub mod skill_audit;
pub mod skillogy;
pub mod skills;
pub mod slots;
pub mod steering;
pub mod step_budget;
pub mod subagent_transcript;
pub mod telemetry_corpus;
pub mod time_window;
pub(crate) mod tool_call_ids;
pub mod untrusted_output;
pub mod verification;
pub mod web;
pub mod work_intake;
pub(crate) mod work_quantum;
pub mod work_service;
pub mod work_store;
pub mod workflow;
pub mod workspace;

pub use agent::{
    AgentBuild, build_agent, build_agent_with_kg, build_agent_with_ops, build_autohunt_agent,
    build_delegated_agent, build_delegated_agent_with_kg,
};
