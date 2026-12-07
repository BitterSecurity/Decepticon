use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use futures::future::BoxFuture;
use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::Fail;
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

pub mod proxy;

const MAX_CACHE_ENTRIES: usize = 1024;

/// A cumulative spend amount in USD.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Usd(f64);

impl Usd {
    pub fn new(value: f64) -> Option<Self> {
        (value.is_finite() && value >= 0.0).then_some(Self(value))
    }

    pub fn value(self) -> f64 {
        self.0
    }
}

/// A positive USD limit. Zero and negative configured values disable a cap.
#[derive(Clone, Copy, Debug)]
pub struct BudgetCap(Usd);

impl BudgetCap {
    pub fn new(value: f64) -> Option<Self> {
        Usd::new(value).filter(|usd| usd.0 > 0.0).map(Self)
    }

    pub fn value(self) -> f64 {
        self.0.value()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BudgetLimits {
    engagement: Option<BudgetCap>,
    agent: Option<BudgetCap>,
    warn_fraction: f64,
    poll: Duration,
}

impl BudgetLimits {
    pub fn new(engagement_usd: f64, agent_usd: f64, warn_fraction: f64, poll_seconds: f64) -> Self {
        Self {
            engagement: BudgetCap::new(engagement_usd),
            agent: BudgetCap::new(agent_usd),
            warn_fraction: if warn_fraction.is_finite() {
                warn_fraction
            } else {
                0.7
            },
            poll: Duration::from_secs_f64(if poll_seconds.is_finite() {
                poll_seconds.clamp(0.0, 1e10)
            } else {
                5.0
            }),
        }
    }

    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Self {
        let mut number = |name, default| {
            lookup(name)
                .and_then(|raw| raw.trim().parse::<f64>().ok())
                .unwrap_or(default)
        };
        Self::new(
            number("DECEPTICON_BUDGET__ENGAGEMENT_USD", 0.0),
            number("DECEPTICON_BUDGET__PER_AGENT_USD", 0.0),
            number("DECEPTICON_BUDGET__SOFT_WARN_AT_PCT", 0.7),
            number("DECEPTICON_BUDGET__POLL_SECONDS", 5.0),
        )
    }

    pub fn enabled(self) -> bool {
        self.engagement.is_some() || self.agent.is_some()
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ScopeKind {
    Engagement,
    Agent,
}

impl ScopeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Engagement => "engagement",
            Self::Agent => "agent",
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ScopeTag(String);

impl ScopeTag {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub struct BudgetScope {
    pub kind: ScopeKind,
    pub tag: ScopeTag,
    cap: BudgetCap,
}

impl BudgetScope {
    fn for_call(limits: BudgetLimits, engagement: &str, agent: &str) -> Vec<Self> {
        let mut scopes = Vec::with_capacity(2);
        if let Some(cap) = limits.engagement {
            scopes.push(Self {
                kind: ScopeKind::Engagement,
                tag: ScopeTag(format!("engagement:{engagement}")),
                cap,
            });
        }
        if let Some(cap) = limits.agent {
            scopes.push(Self {
                kind: ScopeKind::Agent,
                tag: ScopeTag(format!("agent:{engagement}:{agent}")),
                cap,
            });
        }
        scopes
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Threshold {
    Under,
    Warn,
    Exceeded,
}

#[derive(Clone, Copy, Debug)]
pub struct BudgetDecision {
    pub spent: Usd,
    pub cap: BudgetCap,
    pub used_fraction: f64,
    pub threshold: Threshold,
}

/// Pure policy for validated, nonnegative spend and a positive configured cap.
pub fn decide(spent: Usd, cap: BudgetCap, warn_fraction: f64) -> BudgetDecision {
    let fraction = spent.0 / cap.value();
    let threshold = if fraction >= 1.0 {
        Threshold::Exceeded
    } else if fraction >= warn_fraction {
        Threshold::Warn
    } else {
        Threshold::Under
    };
    BudgetDecision {
        spent,
        cap,
        used_fraction: fraction,
        threshold,
    }
}

#[derive(Clone, Copy)]
struct CachedSpend {
    amount: Usd,
    fetched_at: Instant,
}

#[derive(Default)]
struct BudgetState {
    entries: HashMap<ScopeTag, CachedSpend>,
    order: VecDeque<ScopeTag>,
    warned: HashSet<(ScopeKind, ScopeTag)>,
    disclosed_untracked_spend: bool,
}

impl BudgetState {
    fn get(&mut self, key: &ScopeTag, now: Instant, ttl: Duration) -> Option<Usd> {
        let entry = self.entries.get(key).copied()?;
        if now.duration_since(entry.fetched_at) > ttl {
            self.entries.remove(key);
            self.order.retain(|existing| existing != key);
            None
        } else {
            Some(entry.amount)
        }
    }

    fn set(&mut self, key: ScopeTag, amount: Usd, now: Instant) {
        if !self.entries.contains_key(&key) {
            self.order.push_back(key.clone());
        }
        self.entries.insert(
            key,
            CachedSpend {
                amount,
                fetched_at: now,
            },
        );
        while self.entries.len() > MAX_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }
}

pub type SpendReader = Arc<dyn Fn(String) -> BoxFuture<'static, Result<f64, Fail>> + Send + Sync>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PricingRejection {
    Untracked(Vec<String>),
    InventoryUnavailable,
}

/// Check the selected route and every possible fallback against the proxy's
/// current pricing inventory before a capped model call.
pub type PricingVerifier =
    Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, Result<(), PricingRejection>> + Send + Sync>;

/// A successful spend read is used for this turn; a failed read skips it, as in
/// the Python middleware.
pub struct BudgetMiddleware {
    limits: BudgetLimits,
    agent: String,
    primary_model: String,
    default_fallbacks: Vec<String>,
    fallback_engagement: String,
    spend: SpendReader,
    verify_pricing: PricingVerifier,
    state: Mutex<BudgetState>,
    fetch: Mutex<()>,
}

impl BudgetMiddleware {
    pub fn new(
        limits: BudgetLimits,
        agent: String,
        primary_model: String,
        default_fallbacks: Vec<String>,
        spend: SpendReader,
        verify_pricing: PricingVerifier,
    ) -> Self {
        Self {
            limits,
            agent,
            primary_model,
            default_fallbacks,
            fallback_engagement: std::env::var("DECEPTICON_ENGAGEMENT_ID").unwrap_or_default(),
            spend,
            verify_pricing,
            state: Mutex::new(BudgetState::default()),
            fetch: Mutex::new(()),
        }
    }

    fn scope_names(&self, request: &ModelCall) -> (String, String) {
        let engagement = request
            .state
            .get("engagement_name")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                request
                    .state
                    .get("engagement_id")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
            })
            .or_else(|| {
                (!self.fallback_engagement.is_empty()).then_some(self.fallback_engagement.as_str())
            })
            .unwrap_or("default-engagement");
        (engagement.to_owned(), self.agent.clone())
    }

    fn route_chain(&self, request: &ModelCall) -> Result<Vec<String>, Fail> {
        let selected = crate::model_override::selected_model(request, &self.agent);
        let primary = selected.as_deref().unwrap_or(&self.primary_model);
        if primary.is_empty() {
            return Err(Fail::Py(
                "BudgetCredentialCheckUnavailable",
                "active model ID is unavailable".into(),
            ));
        }
        let controls = crate::run_controls::read(request)?;
        let fallbacks = if controls.contains_key("fallback_models") {
            controls
                .get("fallback_models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        } else if selected.is_some() {
            Vec::new()
        } else {
            self.default_fallbacks.clone()
        };
        let mut routes = vec![primary.to_owned()];
        routes.extend(fallbacks);
        Ok(routes)
    }

    async fn reject_pricing(&self, rejection: PricingRejection, ctx: &NodeCtx) -> Fail {
        match rejection {
            PricingRejection::Untracked(mut methods) => {
                methods.sort();
                methods.dedup();
                let first_disclosure = {
                    let mut state = self.state.lock().await;
                    if state.disclosed_untracked_spend {
                        false
                    } else {
                        state.disclosed_untracked_spend = true;
                        true
                    }
                };
                if first_disclosure {
                    ctx.write(json!({"type":"budget_spend_untracked","methods":&methods}));
                }
                Fail::Py(
                    "BudgetSpendUntracked",
                    format!(
                        "Cannot enforce DECEPTICON_BUDGET__* caps for {}: the LiteLLM route is missing from /model/info or has no verified nonzero input and output price. Configure pricing for every active or fallback route, or remove the budget cap.",
                        methods.join(", ")
                    ),
                )
            }
            PricingRejection::InventoryUnavailable => Fail::Py(
                "BudgetCredentialCheckUnavailable",
                "Cannot verify the active credential chain for DECEPTICON_BUDGET__* caps; model call blocked because an unpriced fallback could bypass the spending limit.".into(),
            ),
        }
    }

    async fn check_scope(&self, scope: BudgetScope, ctx: &NodeCtx) -> Result<(), Fail> {
        let cached = self
            .state
            .lock()
            .await
            .get(&scope.tag, Instant::now(), self.limits.poll);
        let spent = if let Some(cached) = cached {
            cached
        } else {
            let _fetch = self.fetch.lock().await;
            let cached = self
                .state
                .lock()
                .await
                .get(&scope.tag, Instant::now(), self.limits.poll);
            if let Some(cached) = cached {
                cached
            } else {
                let Ok(raw) = (self.spend)(scope.tag.0.clone()).await else {
                    return Ok(());
                };
                let Some(amount) = Usd::new(raw) else {
                    return Ok(());
                };
                self.state
                    .lock()
                    .await
                    .set(scope.tag.clone(), amount, Instant::now());
                amount
            }
        };
        let (decision, first_warning) = {
            let mut state = self.state.lock().await;
            let decision = decide(spent, scope.cap, self.limits.warn_fraction);
            let first_warning = decision.threshold == Threshold::Warn
                && state.warned.insert((scope.kind, scope.tag.clone()));
            (decision, first_warning)
        };
        let payload = json!({
            "scope":scope.kind.as_str(),
            "spent_usd":round_to(decision.spent.0, 4),
            "cap_usd":decision.cap.value(),
            "used_pct":round_to(decision.used_fraction * 100.0, 1)
        });
        let mut usage = payload.clone();
        usage["type"] = json!("budget_usage");
        ctx.write(usage);
        if decision.threshold == Threshold::Exceeded {
            let mut exceeded = payload;
            exceeded["type"] = json!("budget_exceeded");
            ctx.write(exceeded);
            return Err(Fail::Py(
                "BudgetExceeded",
                format!(
                    "Budget exceeded ({}): spent ${:.4} of ${:.2} cap. Raise the cap via DECEPTICON_BUDGET__* or end the engagement.",
                    scope.kind.as_str(),
                    decision.spent.0,
                    decision.cap.value()
                ),
            ));
        }
        if first_warning {
            let mut warning = payload;
            warning["type"] = json!("budget_warning");
            ctx.write(warning);
        }
        Ok(())
    }
}

fn round_to(value: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    (value * factor).round_ties_even() / factor
}

/// Append the budget tags without replacing other model settings or metadata.
pub fn tag_settings(
    settings: &Map<String, Value>,
    engagement: &str,
    agent: &str,
) -> Result<Map<String, Value>, Fail> {
    let mut tagged = settings.clone();
    let mut extra = match tagged.remove("extra_body") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map,
        _ => {
            return Err(Fail::Py(
                "ValueError",
                "model_settings.extra_body must be an object".into(),
            ));
        }
    };
    let mut metadata = match extra.remove("metadata") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map,
        _ => {
            return Err(Fail::Py(
                "ValueError",
                "model_settings.extra_body.metadata must be an object".into(),
            ));
        }
    };
    let mut tags = match metadata.remove("tags") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(tags)) if tags.iter().all(Value::is_string) => tags,
        _ => {
            return Err(Fail::Py(
                "ValueError",
                "model_settings.extra_body.metadata.tags must be a string array".into(),
            ));
        }
    };
    for tag in [
        format!("engagement:{engagement}"),
        format!("agent:{engagement}:{agent}"),
    ] {
        if !tags
            .iter()
            .any(|existing| existing.as_str() == Some(tag.as_str()))
        {
            tags.push(json!(tag));
        }
    }
    metadata.insert("tags".into(), json!(tags));
    extra.insert("metadata".into(), Value::Object(metadata));
    tagged.insert("extra_body".into(), Value::Object(extra));
    Ok(tagged)
}

impl Middleware for BudgetMiddleware {
    fn name(&self) -> String {
        "BudgetMiddleware".into()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            if !self.limits.enabled() {
                return next.run(request).await;
            }
            let routes = self.route_chain(&request)?;
            if let Err(rejection) = (self.verify_pricing)(routes).await {
                return Err(self.reject_pricing(rejection, &request.ctx).await);
            }
            let (engagement, agent) = self.scope_names(&request);
            for scope in BudgetScope::for_call(self.limits, &engagement, &agent) {
                self.check_scope(scope, &request.ctx).await?;
            }
            request.model_settings = tag_settings(&request.model_settings, &engagement, &agent)?;
            next.run(request).await
        })
    }
}

#[cfg(test)]
mod tests;
