//! Model router: picks the model for each request from what the task
//! needs, instead of sending every request to the most capable model.
//!
//! 1. **Task class** from the prompt (`classify`): simple edit, bug
//!    investigation, refactoring, review, exploration, summary or general.
//!    Subagents and compaction set their class directly.
//! 2. **Profile** per class: `small`, `fast`, `default` (the model the user
//!    selected), `reasoning`, `capable`, `review`. A failed verification
//!    round or a loop warning moves the rest of the run one step up the
//!    ladder `small < fast < default/reasoning < capable`.
//! 3. **Chain** per profile: models from settings, else derived from the
//!    selected model (fast/small: the cheapest small-tier model of the same
//!    provider; review: a model from another connected provider). The
//!    selected model is always the last fallback.
//! 4. **Filters**: providers whose circuit is open (`failureThreshold`
//!    consecutive failures, or one auth failure) are skipped until the
//!    cooldown ends; models whose context window is too small for the
//!    request are skipped; near a run or session budget the cheapest
//!    profile is used and models whose estimated request cost exceeds the
//!    remaining budget are skipped. An exhausted session budget refuses.
//! 5. **Fallback**: the agent tries the chain in order; a provider error
//!    (after `retriesBeforeFallback` retries) moves to the next model.
//!
//! With default settings routing can only pick models of the selected
//! model's price or lower: `reasoning` and `capable` are the selected model
//! unless configured.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{AgentError, ProviderErrorKind, Result};
use crate::model::ModelInfo;
use crate::provider::Provider;
use crate::types::Usage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskClass {
    SimpleEdit,
    Investigation,
    Refactor,
    Review,
    Explore,
    Summarize,
    General,
}

impl TaskClass {
    pub const ALL: [TaskClass; 7] = [
        Self::SimpleEdit,
        Self::Investigation,
        Self::Refactor,
        Self::Review,
        Self::Explore,
        Self::Summarize,
        Self::General,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SimpleEdit => "simple_edit",
            Self::Investigation => "investigation",
            Self::Refactor => "refactor",
            Self::Review => "review",
            Self::Explore => "explore",
            Self::Summarize => "summarize",
            Self::General => "general",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == s.trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Small,
    Fast,
    /// The model the user selected.
    Default,
    Reasoning,
    Capable,
    Review,
}

impl Profile {
    pub const ALL: [Profile; 6] = [
        Self::Small,
        Self::Fast,
        Self::Default,
        Self::Reasoning,
        Self::Capable,
        Self::Review,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Fast => "fast",
            Self::Default => "default",
            Self::Reasoning => "reasoning",
            Self::Capable => "capable",
            Self::Review => "review",
        }
    }

    fn level(self) -> u8 {
        match self {
            Self::Small => 0,
            Self::Fast => 1,
            Self::Default | Self::Reasoning | Self::Review => 2,
            Self::Capable => 3,
        }
    }

    /// `steps` levels up the ladder. Review is not escalated.
    pub fn escalate(self, steps: u8) -> Self {
        if steps == 0 || self == Self::Review {
            return self;
        }
        match self.level().saturating_add(steps) {
            0 => Self::Small,
            1 => Self::Fast,
            2 => Self::Reasoning,
            _ => Self::Capable,
        }
    }
}

pub fn default_profile(class: TaskClass) -> Profile {
    match class {
        TaskClass::SimpleEdit | TaskClass::Explore => Profile::Fast,
        TaskClass::Investigation => Profile::Reasoning,
        TaskClass::Refactor => Profile::Capable,
        TaskClass::Review => Profile::Review,
        TaskClass::Summarize => Profile::Small,
        TaskClass::General => Profile::Default,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterSettings {
    pub enabled: bool,
    /// Model chains per profile (`provider/id`, best first). A profile
    /// that is not listed is derived from the selected model.
    pub profiles: BTreeMap<Profile, Vec<String>>,
    /// Profile per task class, overriding `default_profile`.
    pub classes: BTreeMap<TaskClass, Profile>,
    /// Try the next model in the chain when a provider fails.
    pub fallback: bool,
    /// Retries on one model before falling back (the last model gets the
    /// normal retry count).
    pub retries_before_fallback: u32,
    /// Move up a profile after a failed verification or a loop warning.
    pub escalate_on_failure: bool,
    /// Consecutive failures that open a provider's circuit.
    pub failure_threshold: u32,
    /// How long an open circuit skips the provider.
    pub cooldown_secs: u64,
    /// Spend limit for the whole session, in USD.
    pub session_max_cost_usd: Option<f64>,
    /// Past this fraction of the run or session budget, use the cheapest profile.
    pub downgrade_ratio: f64,
}

impl Default for RouterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            profiles: BTreeMap::new(),
            classes: BTreeMap::new(),
            fallback: true,
            retries_before_fallback: 1,
            escalate_on_failure: true,
            failure_threshold: 3,
            cooldown_secs: 120,
            session_max_cost_usd: None,
            downgrade_ratio: 0.8,
        }
    }
}

impl RouterSettings {
    pub fn profile_for(&self, class: TaskClass) -> Profile {
        self.classes
            .get(&class)
            .copied()
            .unwrap_or_else(|| default_profile(class))
    }
}

// ---- classification ----------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Classification {
    pub class: TaskClass,
    /// Matched signals, for `/router classify` and traces.
    pub reasons: Vec<String>,
}

struct Signals {
    review: Regex,
    refactor: Regex,
    bug: Regex,
    small: Regex,
    cosmetic: Regex,
    explore: Regex,
    summarize: Regex,
    broad: Regex,
    path: Regex,
}

fn signals() -> &'static Signals {
    static S: OnceLock<Signals> = OnceLock::new();
    S.get_or_init(|| {
        let re = |p: &str| Regex::new(&format!("(?i){p}")).expect("router pattern");
        Signals {
            review: re(
                r"\b(code[- ]review|review (the|this|my|these|a|our)\b|review\b.*\b(diff|change|pr|pull request|patch|commit)|audit the (diff|change)|tinjau|periksa (kode|perubahan|pr))",
            ),
            refactor: re(
                r"\b(refactor\w*|restructur\w*|re-?architect\w*|reorgani[sz]\w*|migrat\w*|split (the |this )?(module|file|crate|class)|extract (a |the )?(module|trait|interface|service|class)|decouple|modulari[sz]\w*|rewrite|redesign|across (the |all )?(codebase|repo|modules|files))\b",
            ),
            bug: re(
                r"\b(bug|fix\w*|error|errors|crash\w*|fail\w*|broken|regression|panic\w*|exception|stack ?trace|traceback|not working|doesn'?t work|wrong|incorrect|unexpected|debug\w*|investigat\w*|why (does|is|do)|root cause|leak\w*|race|deadlock|timeout|perbaiki|galat|gagal|rusak|salah)\b",
            ),
            small: re(
                r"\b(rename|typo|spelling|comment|docstring|bump|version|update the (text|string|message|label|copy)|change .{1,60} to |replace .{1,60} with|add (an? )?(import|log|comment|field|flag|option|test case)|remove (an? )?(unused|dead|import|log|comment)|format|lint|whitespace|ganti|ubah nama)\b",
            ),
            cosmetic: re(r"\b(typo\w*|spelling|wording|whitespace|formatting|indentation|comment|docstring)\b"),
            explore: re(
                r"^(where|what|which|how|find|list|show|explain|describe|jelaskan|di mana|apa|bagaimana)\b|\b(where is|where are|find (all|the|where)|which files?|how does)\b",
            ),
            summarize: re(r"\b(summari[sz]e|summary|tl;?dr|ringkas\w*|rangkum\w*)\b"),
            broad: re(
                r"\b(all|every|entire|whole|across|throughout|codebase|project-wide|semua|seluruh)\b",
            ),
            path: re(r"[\w.\-]+/[\w.\-/]+|\b[\w\-]+\.(rs|ts|tsx|js|jsx|py|go|java|kt|rb|php|cs|cpp|c|h|swift|toml|json|ya?ml|md)\b"),
        }
    })
}

/// Classifies a task prompt. Conservative: `simple_edit` needs a short
/// prompt with a small-change verb, at most two files and no bug,
/// refactor or broad-scope words; anything unclear is `general`.
pub fn classify(text: &str) -> Classification {
    let s = signals();
    let t = text.trim();
    let first: String = t.chars().take(2000).collect();
    let mut reasons = Vec::new();
    let hit = |re: &Regex, label: &str, reasons: &mut Vec<String>| {
        re.find(&first).map(|m| {
            reasons.push(format!("{label}: \"{}\"", m.as_str().trim()));
        })
    };
    let paths = s.path.find_iter(&first).count();
    let chars = t.chars().count();
    if hit(&s.review, "review", &mut reasons).is_some() {
        return Classification {
            class: TaskClass::Review,
            reasons,
        };
    }
    if hit(&s.refactor, "refactor", &mut reasons).is_some() {
        return Classification {
            class: TaskClass::Refactor,
            reasons,
        };
    }
    let broad = hit(&s.broad, "broad scope", &mut reasons).is_some();
    // "fix the typo": a bug word that only means a cosmetic change.
    let bug_terms: Vec<String> = s
        .bug
        .find_iter(&first)
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect();
    let cosmetic = s.cosmetic.find(&first).is_some();
    let only_fix = !bug_terms.is_empty() && bug_terms.iter().all(|t| t.starts_with("fix"));
    let bug = !bug_terms.is_empty() && !(only_fix && cosmetic && chars <= 240 && paths <= 2);
    if bug {
        reasons.push(format!("bug: \"{}\"", bug_terms[0]));
        return Classification {
            class: TaskClass::Investigation,
            reasons,
        };
    }
    if hit(&s.summarize, "summary", &mut reasons).is_some() && chars < 400 {
        return Classification {
            class: TaskClass::Summarize,
            reasons,
        };
    }
    let small = hit(&s.small, "small change", &mut reasons).is_some();
    if small && !broad && chars <= 240 && paths <= 2 {
        reasons.push(format!("{chars} chars, {paths} file(s)"));
        return Classification {
            class: TaskClass::SimpleEdit,
            reasons,
        };
    }
    if hit(&s.explore, "question", &mut reasons).is_some() && chars <= 300 && !small {
        return Classification {
            class: TaskClass::Explore,
            reasons,
        };
    }
    reasons.push("no clear signal".into());
    Classification {
        class: TaskClass::General,
        reasons,
    }
}

// ---- provider health -----------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub successes: u64,
    pub failures: u64,
    pub consecutive_failures: u32,
    pub last_error: Option<ProviderErrorKind>,
    pub avg_latency_ms: u64,
    /// Seconds until the circuit closes again (0: closed).
    pub open_for_secs: u64,
    #[serde(skip)]
    open_until: Option<Instant>,
    #[serde(skip)]
    latency_total_ms: u64,
}

impl Health {
    fn is_open(&self, now: Instant) -> bool {
        self.open_until.is_some_and(|t| t > now)
    }
}

/// Whether an error is worth trying another model for.
pub fn fallback_worthy(e: &AgentError) -> bool {
    e.provider_kind().is_some()
}

/// Whether an error says something about the provider (not the request).
fn counts_against_health(kind: ProviderErrorKind) -> bool {
    !matches!(
        kind,
        ProviderErrorKind::BadRequest | ProviderErrorKind::ContextOverflow
    )
}

// ---- routing --------------------------------------------------------------------

/// Builds the model and provider for a `provider/id` spec. Errors when the
/// model is unknown or its provider has no credentials.
pub type ModelFactory = Arc<dyn Fn(&str) -> Result<(ModelInfo, Arc<dyn Provider>)> + Send + Sync>;

/// How the calling agent constrains routing.
#[derive(Debug, Clone, Default)]
pub struct RouteScope {
    /// Fixed class (subagents, compaction); `None` classifies the prompt.
    pub class: Option<TaskClass>,
    /// The agent's model was chosen explicitly (agent file `model:`); do not route.
    pub pinned: bool,
    /// `provider/id` of the model that wrote the code, avoided for review.
    pub author: Option<String>,
}

pub struct RouteQuery<'a> {
    pub class: TaskClass,
    pub current: &'a ModelInfo,
    pub current_provider: &'a Arc<dyn Provider>,
    /// Estimated input tokens of the request.
    pub input_tokens: u64,
    pub run_spent_usd: f64,
    pub run_budget_usd: Option<f64>,
    pub escalate: u8,
    pub scope: &'a RouteScope,
}

#[derive(Clone)]
pub struct Candidate {
    pub model: ModelInfo,
    pub provider: Arc<dyn Provider>,
}

impl Candidate {
    pub fn spec(&self) -> String {
        spec_of(&self.model)
    }
}

pub fn spec_of(m: &ModelInfo) -> String {
    format!("{}/{}", m.provider, m.id)
}

/// One routing decision, for notices, `/router` and traces.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteDecision {
    pub class: TaskClass,
    pub profile: Profile,
    /// The first model tried.
    pub model: String,
    /// The rest of the chain, in fallback order.
    pub fallbacks: Vec<String>,
    /// Models left out, with the reason.
    pub skipped: Vec<(String, String)>,
    pub reasons: Vec<String>,
    /// Estimated cost of this request on the chosen model.
    pub est_cost_usd: f64,
    /// For review: the chosen model differs from the author's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub independent: Option<bool>,
}

pub struct Route {
    pub decision: RouteDecision,
    pub candidates: Vec<Candidate>,
}

/// Estimated USD for one request: the input plus a typical reply.
pub fn estimate_cost(m: &ModelInfo, input_tokens: u64) -> f64 {
    let out = u64::from(m.max_tokens.clamp(1, 4096));
    (input_tokens as f64 * m.cost.input + out as f64 * m.cost.output) / 1_000_000.0
}

fn is_small_tier(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    let skip = [
        "embed",
        "tts",
        "audio",
        "image",
        "realtime",
        "transcribe",
        "moderation",
        "vision-preview",
    ];
    if skip.iter().any(|s| id.contains(s)) {
        return false;
    }
    [
        "haiku", "mini", "flash", "nano", "lite", "small", "8b", "instant",
    ]
    .iter()
    .any(|t| id.contains(t))
}

pub struct Router {
    enabled: AtomicBool,
    settings: RouterSettings,
    factory: Option<ModelFactory>,
    /// Connected models: siblings for fast/small, another provider for review.
    catalog: Vec<ModelInfo>,
    /// Preferred models for an independent review, best first.
    review_pool: Vec<String>,
    providers: Mutex<HashMap<String, Arc<dyn Provider>>>,
    health: Mutex<HashMap<String, Health>>,
    session_spent: Mutex<f64>,
    recent: Mutex<VecDeque<RouteDecision>>,
}

impl std::fmt::Debug for Router {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Router")
            .field("enabled", &self.is_enabled())
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Default for Router {
    fn default() -> Self {
        Self::new(
            RouterSettings {
                enabled: false,
                ..Default::default()
            },
            None,
            Vec::new(),
            Vec::new(),
        )
    }
}

impl Router {
    pub fn new(
        settings: RouterSettings,
        factory: Option<ModelFactory>,
        catalog: Vec<ModelInfo>,
        review_pool: Vec<String>,
    ) -> Self {
        Self {
            enabled: AtomicBool::new(settings.enabled),
            settings,
            factory,
            catalog,
            review_pool,
            providers: Mutex::new(HashMap::new()),
            health: Mutex::new(HashMap::new()),
            session_spent: Mutex::new(0.0),
            recent: Mutex::new(VecDeque::new()),
        }
    }

    /// Keeps the health table, session spend and on/off switch of `old`
    /// (when the router is rebuilt after a login).
    pub fn with_state_of(self, old: &Router) -> Self {
        if let (Ok(mut h), Ok(o)) = (self.health.lock(), old.health.lock()) {
            *h = o.clone();
        }
        if let Ok(mut s) = self.session_spent.lock() {
            *s = old.session_spent();
        }
        self.set_enabled(old.is_enabled());
        self
    }

    /// A router that always uses the agent's own model.
    pub fn disabled() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn settings(&self) -> &RouterSettings {
        &self.settings
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    pub fn session_spent(&self) -> f64 {
        self.session_spent.lock().map(|s| *s).unwrap_or(0.0)
    }

    pub fn health(&self) -> BTreeMap<String, Health> {
        let now = Instant::now();
        self.health
            .lock()
            .map(|h| {
                h.iter()
                    .map(|(k, v)| {
                        let mut v = v.clone();
                        v.open_for_secs = v
                            .open_until
                            .map_or(0, |t| t.saturating_duration_since(now).as_secs());
                        (k.clone(), v)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn recent(&self) -> Vec<RouteDecision> {
        self.recent
            .lock()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The models of a profile before filtering, best first, ending with
    /// the selected model. Second value: derived (not configured).
    pub fn chain(&self, profile: Profile, current: &ModelInfo) -> (Vec<String>, bool) {
        let cur = spec_of(current);
        let (mut list, derived) = match self.settings.profiles.get(&profile) {
            Some(l) if !l.is_empty() => (l.clone(), false),
            _ => (self.derive(profile, current), true),
        };
        if !list.contains(&cur) {
            list.push(cur);
        }
        let mut seen = std::collections::HashSet::new();
        list.retain(|s| seen.insert(s.clone()));
        (list, derived)
    }

    fn derive(&self, profile: Profile, current: &ModelInfo) -> Vec<String> {
        match profile {
            Profile::Small | Profile::Fast => {
                if is_small_tier(&current.id) {
                    return vec![spec_of(current)];
                }
                let mut sib: Vec<&ModelInfo> = self
                    .catalog
                    .iter()
                    .filter(|m| m.provider == current.provider && is_small_tier(&m.id))
                    .collect();
                // Cheapest known price first; unknown (0) prices last.
                sib.sort_by(|a, b| {
                    let key = |m: &ModelInfo| {
                        if m.cost.output > 0.0 {
                            m.cost.output
                        } else {
                            f64::MAX
                        }
                    };
                    key(a).total_cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
                });
                sib.first().map(|m| vec![spec_of(m)]).unwrap_or_default()
            }
            Profile::Review => self
                .review_pool
                .iter()
                .filter(|s| !s.starts_with(&format!("{}/", current.provider)))
                .take(2)
                .cloned()
                .collect(),
            Profile::Default | Profile::Reasoning | Profile::Capable => Vec::new(),
        }
    }

    fn provider_for(&self, spec: &str, q: &RouteQuery<'_>) -> Result<Candidate> {
        if spec == spec_of(q.current) {
            return Ok(Candidate {
                model: q.current.clone(),
                provider: q.current_provider.clone(),
            });
        }
        let factory = self
            .factory
            .as_ref()
            .ok_or_else(|| AgentError::Config("no model factory".into()))?;
        if let Some(p) = self
            .providers
            .lock()
            .ok()
            .and_then(|m| m.get(spec).cloned())
        {
            let (model, _) = factory(spec)?;
            return Ok(Candidate { model, provider: p });
        }
        let (model, provider) = factory(spec)?;
        if let Ok(mut m) = self.providers.lock() {
            m.insert(spec.to_string(), provider.clone());
        }
        Ok(Candidate { model, provider })
    }

    /// Chooses the models for one request, in fallback order. `Err` when
    /// the session budget is used up.
    pub fn route(&self, q: &RouteQuery<'_>) -> Result<Route> {
        let current = Candidate {
            model: q.current.clone(),
            provider: q.current_provider.clone(),
        };
        if let Some(max) = self.settings.session_max_cost_usd.filter(|m| *m > 0.0)
            && self.session_spent() >= max
        {
            return Err(AgentError::Invalid(format!(
                "session budget of ${max:.2} is used up (${:.2} spent); raise router.sessionMaxCostUsd or start a new session",
                self.session_spent()
            )));
        }
        if !self.is_enabled() || q.scope.pinned {
            let reason = if q.scope.pinned {
                "model pinned by the agent definition"
            } else {
                "router off"
            };
            return Ok(Route {
                decision: RouteDecision {
                    class: q.class,
                    profile: Profile::Default,
                    model: current.spec(),
                    fallbacks: Vec::new(),
                    skipped: Vec::new(),
                    reasons: vec![reason.into()],
                    est_cost_usd: estimate_cost(q.current, q.input_tokens),
                    independent: None,
                },
                candidates: vec![current],
            });
        }
        let mut reasons = Vec::new();
        let base = self.settings.profile_for(q.class);
        let mut profile = if self.settings.escalate_on_failure {
            base.escalate(q.escalate)
        } else {
            base
        };
        if profile != base {
            reasons.push(format!("escalated from {} after a failure", base.as_str()));
        }
        // Budget pressure: the tighter of run and session budgets.
        let remaining = {
            let run = q
                .run_budget_usd
                .filter(|b| *b > 0.0)
                .map(|b| (b, q.run_spent_usd));
            let ses = self
                .settings
                .session_max_cost_usd
                .filter(|b| *b > 0.0)
                .map(|b| (b, self.session_spent()));
            [run, ses]
                .into_iter()
                .flatten()
                .map(|(b, s)| (b - s, s / b))
                .min_by(|a, b| a.0.total_cmp(&b.0))
        };
        if let Some((_, used)) = remaining
            && used >= self.settings.downgrade_ratio
            && profile.level() > Profile::Fast.level()
            && profile != Profile::Review
        {
            reasons.push(format!(
                "{:.0}% of the budget used: cheapest profile",
                used * 100.0
            ));
            profile = Profile::Fast;
        }
        reasons.push(format!("{} → {}", q.class.as_str(), profile.as_str()));

        let (chain, derived) = self.chain(profile, q.current);
        if derived && profile != Profile::Default {
            reasons.push("profile derived from the selected model".into());
        }
        let now = Instant::now();
        let health = self.health.lock().map(|h| h.clone()).unwrap_or_default();
        let mut kept: Vec<Candidate> = Vec::new();
        let mut parked: Vec<Candidate> = Vec::new();
        let mut skipped: Vec<(String, String)> = Vec::new();
        for spec in &chain {
            let c = match self.provider_for(spec, q) {
                Ok(c) => c,
                Err(e) => {
                    skipped.push((spec.clone(), e.to_string()));
                    continue;
                }
            };
            let need = q.input_tokens + u64::from(c.model.max_tokens.min(4096));
            if u64::from(c.model.context_window) < need {
                skipped.push((
                    spec.clone(),
                    format!("context window {} < {need} tokens", c.model.context_window),
                ));
                continue;
            }
            if health
                .get(&c.model.provider)
                .is_some_and(|h| h.is_open(now))
            {
                skipped.push((
                    spec.clone(),
                    format!("{} is unhealthy (circuit open)", c.model.provider),
                ));
                parked.push(c);
                continue;
            }
            if let Some((rem, _)) = remaining
                && estimate_cost(&c.model, q.input_tokens) > rem.max(0.0)
            {
                skipped.push((
                    spec.clone(),
                    format!(
                        "estimated ${:.4} exceeds the remaining ${:.4}",
                        estimate_cost(&c.model, q.input_tokens),
                        rem.max(0.0)
                    ),
                ));
                parked.push(c);
                continue;
            }
            if let Some(author) = &q.scope.author
                && profile == Profile::Review
                && c.spec() == *author
            {
                parked.push(c);
                continue;
            }
            kept.push(c);
        }
        // Better a parked model (unhealthy, over budget, the author) than none:
        // the cheapest first.
        if kept.is_empty() {
            parked.sort_by(|a, b| {
                estimate_cost(&a.model, q.input_tokens)
                    .total_cmp(&estimate_cost(&b.model, q.input_tokens))
            });
            if !parked.is_empty() {
                reasons.push("no model passed the filters; using the cheapest remaining".into());
            }
            kept = parked;
        } else {
            kept.extend(
                parked
                    .into_iter()
                    .filter(|p| q.scope.author.as_deref() == Some(&p.spec())),
            );
        }
        if kept.is_empty() {
            kept.push(current);
            reasons.push("falling back to the selected model".into());
        }
        if !self.settings.fallback {
            kept.truncate(1);
        }
        let independent = (profile == Profile::Review).then(|| {
            q.scope
                .author
                .as_deref()
                .is_none_or(|a| kept[0].spec() != a)
        });
        let decision = RouteDecision {
            class: q.class,
            profile,
            model: kept[0].spec(),
            fallbacks: kept[1..].iter().map(Candidate::spec).collect(),
            skipped,
            reasons,
            est_cost_usd: estimate_cost(&kept[0].model, q.input_tokens),
            independent,
        };
        if let Ok(mut r) = self.recent.lock() {
            r.push_back(decision.clone());
            while r.len() > 30 {
                r.pop_front();
            }
        }
        Ok(Route {
            decision,
            candidates: kept,
        })
    }

    pub fn record_success(&self, model: &ModelInfo, latency: Duration, usage: &Usage) {
        if let Ok(mut s) = self.session_spent.lock() {
            *s += usage.cost.total;
        }
        if let Ok(mut h) = self.health.lock() {
            let e = h.entry(model.provider.clone()).or_default();
            e.successes += 1;
            e.consecutive_failures = 0;
            e.open_until = None;
            e.latency_total_ms += latency.as_millis() as u64;
            e.avg_latency_ms = e.latency_total_ms / e.successes.max(1);
        }
    }

    pub fn record_failure(&self, model: &ModelInfo, err: &AgentError) {
        let Some(kind) = err.provider_kind() else {
            return;
        };
        if !counts_against_health(kind) {
            return;
        }
        if let Ok(mut h) = self.health.lock() {
            let e = h.entry(model.provider.clone()).or_default();
            e.failures += 1;
            e.consecutive_failures += 1;
            e.last_error = Some(kind);
            let cool = Duration::from_secs(self.settings.cooldown_secs.max(1));
            // Credentials do not fix themselves: open at once, for longer.
            if kind == ProviderErrorKind::Auth {
                e.open_until = Some(Instant::now() + cool * 10);
            } else if e.consecutive_failures >= self.settings.failure_threshold.max(1) {
                e.open_until = Some(Instant::now() + cool);
            }
        }
    }

    /// Text for `/router`.
    pub fn render(&self, current: &ModelInfo) -> String {
        let mut s = format!(
            "Model router: {}. Selected model: {}.\n",
            if self.is_enabled() {
                "on"
            } else {
                "off (every request uses the selected model)"
            },
            spec_of(current)
        );
        s.push_str("Profiles (fallback order):\n");
        for p in Profile::ALL {
            let (chain, derived) = self.chain(p, current);
            s.push_str(&format!(
                "  {:<9} {}{}\n",
                p.as_str(),
                chain.join(" → "),
                if derived && p != Profile::Default {
                    "  (derived)"
                } else {
                    ""
                }
            ));
        }
        s.push_str("Classes: ");
        let classes: Vec<String> = TaskClass::ALL
            .iter()
            .map(|c| format!("{}→{}", c.as_str(), self.settings.profile_for(*c).as_str()))
            .collect();
        s.push_str(&classes.join(", "));
        s.push('\n');
        let health = self.health();
        if !health.is_empty() {
            s.push_str("Provider health:\n");
            for (p, h) in health {
                s.push_str(&format!(
                    "  {p}: {} ok, {} failed ({} in a row{}), avg {} ms{}\n",
                    h.successes,
                    h.failures,
                    h.consecutive_failures,
                    h.last_error
                        .map(|k| format!(", last {k:?}"))
                        .unwrap_or_default(),
                    h.avg_latency_ms,
                    if h.open_for_secs > 0 {
                        format!(", skipped for {} s", h.open_for_secs)
                    } else {
                        String::new()
                    }
                ));
            }
        }
        let spent = self.session_spent();
        s.push_str(&format!(
            "Session spend: ${spent:.4}{}\n",
            self.settings
                .session_max_cost_usd
                .map(|m| format!(" of ${m:.2}"))
                .unwrap_or_default()
        ));
        if let Some(d) = self.recent().last() {
            s.push_str(&format!(
                "Last route: {} → {} ({}){}",
                d.class.as_str(),
                d.model,
                d.reasons.join("; "),
                if d.skipped.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; skipped {}",
                        d.skipped
                            .iter()
                            .map(|(m, w)| format!("{m}: {w}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            ));
        }
        s.trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Api, ModelCost};
    use crate::provider::scripted::ScriptedProvider;

    fn model(spec: &str, input: f64, output: f64, window: u32) -> ModelInfo {
        let (p, id) = spec.split_once('/').unwrap();
        ModelInfo {
            id: id.into(),
            name: id.into(),
            api: Api::Scripted,
            provider: p.into(),
            base_url: String::new(),
            reasoning: false,
            input: vec!["text".into()],
            context_window: window,
            max_tokens: 4096,
            cost: ModelCost {
                input,
                output,
                ..Default::default()
            },
        }
    }

    fn catalog() -> Vec<ModelInfo> {
        vec![
            model("anthropic/claude-sonnet-4-5", 3.0, 15.0, 200_000),
            model("anthropic/claude-haiku-4-5", 1.0, 5.0, 200_000),
            model("anthropic/claude-opus-4-1", 15.0, 75.0, 200_000),
            model("openai/gpt-5", 1.25, 10.0, 400_000),
            model("openai/gpt-5-mini", 0.25, 2.0, 400_000),
            model("tiny/small-8b", 0.1, 0.1, 8_000),
        ]
    }

    fn router(settings: RouterSettings) -> Router {
        let cat = catalog();
        let lookup = cat.clone();
        let factory: ModelFactory = Arc::new(move |spec: &str| {
            let m = lookup
                .iter()
                .find(|m| spec_of(m) == spec)
                .cloned()
                .ok_or_else(|| AgentError::Config(format!("no credentials for {spec}")))?;
            Ok((
                m,
                Arc::new(ScriptedProvider::new(Vec::new())) as Arc<dyn Provider>,
            ))
        });
        Router::new(
            settings,
            Some(factory),
            cat,
            vec!["openai/gpt-5".into(), "anthropic/claude-sonnet-4-5".into()],
        )
    }

    fn query<'a>(
        class: TaskClass,
        current: &'a ModelInfo,
        p: &'a Arc<dyn Provider>,
        scope: &'a RouteScope,
    ) -> RouteQuery<'a> {
        RouteQuery {
            class,
            current,
            current_provider: p,
            input_tokens: 2000,
            run_spent_usd: 0.0,
            run_budget_usd: None,
            escalate: 0,
            scope,
        }
    }

    #[test]
    fn classifies_tasks_conservatively() {
        let cases = [
            (
                "Fix the bug where users are logged out after a token refresh",
                TaskClass::Investigation,
            ),
            (
                "Tests fail with a panic in parse_header",
                TaskClass::Investigation,
            ),
            ("perbaiki bug pada authentication", TaskClass::Investigation),
            (
                "Refactor the payment module into a service and a repository",
                TaskClass::Refactor,
            ),
            (
                "Migrate all handlers from callbacks to async/await",
                TaskClass::Refactor,
            ),
            (
                "Review the diff of this PR for correctness",
                TaskClass::Review,
            ),
            ("Please do a code review of src/auth.rs", TaskClass::Review),
            (
                "Rename `fetch_user` to `load_user` in src/user.rs",
                TaskClass::SimpleEdit,
            ),
            ("Fix the typo in README.md", TaskClass::SimpleEdit),
            (
                "Fix the comment wording in src/lib.rs",
                TaskClass::SimpleEdit,
            ),
            ("Fix the failing login test", TaskClass::Investigation),
            ("Bump the version to 1.2.0", TaskClass::SimpleEdit),
            ("Where is the session token validated?", TaskClass::Explore),
            (
                "Summarize what changed in this session",
                TaskClass::Summarize,
            ),
            (
                "Add rate limiting to the API with a token bucket per client and tests",
                TaskClass::General,
            ),
            (
                "Rename the config option in every file across the codebase",
                TaskClass::Refactor,
            ),
            (
                "Rename the config option in every handler",
                TaskClass::General,
            ),
        ];
        for (text, want) in cases {
            let c = classify(text);
            assert_eq!(c.class, want, "{text}: {:?}", c.reasons);
            assert!(!c.reasons.is_empty());
        }
    }

    #[test]
    fn derived_profiles_never_exceed_the_selected_model() {
        let r = router(RouterSettings::default());
        let cur = catalog()[0].clone();
        assert_eq!(
            r.chain(Profile::Fast, &cur).0,
            ["anthropic/claude-haiku-4-5", "anthropic/claude-sonnet-4-5"]
        );
        assert_eq!(
            r.chain(Profile::Reasoning, &cur).0,
            ["anthropic/claude-sonnet-4-5"]
        );
        assert_eq!(
            r.chain(Profile::Capable, &cur).0,
            ["anthropic/claude-sonnet-4-5"],
            "no automatic opus"
        );
        assert_eq!(
            r.chain(Profile::Review, &cur).0,
            ["openai/gpt-5", "anthropic/claude-sonnet-4-5"]
        );
        let haiku = catalog()[1].clone();
        assert_eq!(
            r.chain(Profile::Fast, &haiku).0,
            ["anthropic/claude-haiku-4-5"]
        );
    }

    #[test]
    fn routes_by_class_escalates_and_keeps_review_independent() {
        let mut s = RouterSettings::default();
        s.profiles
            .insert(Profile::Capable, vec!["anthropic/claude-opus-4-1".into()]);
        let r = router(s);
        let cur = catalog()[0].clone();
        let p: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(Vec::new()));
        let scope = RouteScope::default();
        let d = r
            .route(&query(TaskClass::SimpleEdit, &cur, &p, &scope))
            .unwrap()
            .decision;
        assert_eq!(
            (d.profile, d.model.as_str()),
            (Profile::Fast, "anthropic/claude-haiku-4-5")
        );
        assert_eq!(d.fallbacks, ["anthropic/claude-sonnet-4-5"]);
        let mut q = query(TaskClass::SimpleEdit, &cur, &p, &scope);
        q.escalate = 1;
        let d = r.route(&q).unwrap().decision;
        assert_eq!(d.profile, Profile::Reasoning);
        assert!(
            d.reasons[0].contains("escalated from fast"),
            "{:?}",
            d.reasons
        );
        q.escalate = 5;
        assert_eq!(
            r.route(&q).unwrap().decision.model,
            "anthropic/claude-opus-4-1"
        );
        let d = r
            .route(&query(TaskClass::Refactor, &cur, &p, &scope))
            .unwrap()
            .decision;
        assert_eq!(d.model, "anthropic/claude-opus-4-1");
        // Review avoids the author even when the author is first in the pool.
        let author = RouteScope {
            author: Some("openai/gpt-5".into()),
            ..Default::default()
        };
        let gpt = catalog()[3].clone();
        let d = r
            .route(&query(TaskClass::Review, &gpt, &p, &author))
            .unwrap()
            .decision;
        assert_eq!(d.model, "anthropic/claude-sonnet-4-5");
        assert_eq!(d.independent, Some(true));
        let pinned = RouteScope {
            pinned: true,
            ..Default::default()
        };
        assert_eq!(
            r.route(&query(TaskClass::SimpleEdit, &cur, &p, &pinned))
                .unwrap()
                .decision
                .model,
            "anthropic/claude-sonnet-4-5"
        );
    }

    #[test]
    fn health_opens_the_circuit_and_skips_the_provider() {
        let mut s = RouterSettings::default();
        s.profiles.insert(
            Profile::Fast,
            vec![
                "openai/gpt-5-mini".into(),
                "anthropic/claude-haiku-4-5".into(),
            ],
        );
        s.failure_threshold = 2;
        let r = router(s);
        let cur = catalog()[0].clone();
        let p: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(Vec::new()));
        let scope = RouteScope::default();
        let mini = catalog()[4].clone();
        let overloaded = AgentError::provider(ProviderErrorKind::Overloaded, "busy");
        r.record_failure(&mini, &overloaded);
        assert_eq!(
            r.route(&query(TaskClass::SimpleEdit, &cur, &p, &scope))
                .unwrap()
                .decision
                .model,
            "openai/gpt-5-mini",
            "one failure is not enough"
        );
        r.record_failure(&mini, &overloaded);
        let d = r
            .route(&query(TaskClass::SimpleEdit, &cur, &p, &scope))
            .unwrap()
            .decision;
        assert_eq!(d.model, "anthropic/claude-haiku-4-5");
        assert!(
            d.skipped[0].1.contains("openai is unhealthy"),
            "{:?}",
            d.skipped
        );
        assert_eq!(r.health()["openai"].consecutive_failures, 2);
        assert!(r.health()["openai"].open_for_secs > 0);
        r.record_success(&mini, Duration::from_millis(40), &Usage::default());
        assert_eq!(
            r.route(&query(TaskClass::SimpleEdit, &cur, &p, &scope))
                .unwrap()
                .decision
                .model,
            "openai/gpt-5-mini"
        );
        // Bad requests say nothing about the provider.
        for _ in 0..5 {
            r.record_failure(
                &mini,
                &AgentError::provider(ProviderErrorKind::BadRequest, "schema"),
            );
        }
        assert_eq!(r.health()["openai"].consecutive_failures, 0);
        // An auth failure opens the circuit at once.
        r.record_failure(&mini, &AgentError::provider(ProviderErrorKind::Auth, "401"));
        assert!(r.health()["openai"].open_for_secs > 120);
    }

    #[test]
    fn budget_downgrades_skips_expensive_models_and_refuses_when_spent() {
        let mut s = RouterSettings::default();
        s.profiles
            .insert(Profile::Reasoning, vec!["anthropic/claude-opus-4-1".into()]);
        s.session_max_cost_usd = Some(1.0);
        let r = router(s);
        let cur = catalog()[0].clone();
        let p: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(Vec::new()));
        let scope = RouteScope::default();
        let mut q = query(TaskClass::Investigation, &cur, &p, &scope);
        assert_eq!(
            r.route(&q).unwrap().decision.model,
            "anthropic/claude-opus-4-1"
        );
        // 85% of the run budget: the cheapest profile.
        q.run_budget_usd = Some(1.0);
        q.run_spent_usd = 0.85;
        let d = r.route(&q).unwrap().decision;
        assert_eq!(
            (d.profile, d.model.as_str()),
            (Profile::Fast, "anthropic/claude-haiku-4-5")
        );
        assert!(
            d.reasons.iter().any(|x| x.contains("85% of the budget")),
            "{:?}",
            d.reasons
        );
        // A request that would cost more than what is left is skipped.
        q.run_spent_usd = 0.5;
        q.input_tokens = 40_000;
        let d = r.route(&q).unwrap().decision;
        assert!(
            d.skipped
                .iter()
                .any(|(m, w)| m.ends_with("opus-4-1") && w.contains("exceeds the remaining")),
            "{:?}",
            d.skipped
        );
        // Context windows are respected.
        q.run_budget_usd = None;
        q.input_tokens = 300_000;
        let d = r.route(&q).unwrap().decision;
        assert!(
            d.skipped.iter().all(|(_, w)| w.contains("context window")),
            "{:?}",
            d.skipped
        );
        // Session budget.
        r.record_success(
            &cur,
            Duration::from_millis(1),
            &Usage {
                cost: crate::types::Cost {
                    total: 1.2,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        q.input_tokens = 100;
        assert!(
            r.route(&q)
                .err()
                .unwrap()
                .to_string()
                .contains("session budget of $1.00 is used up")
        );
    }

    #[test]
    fn disabled_router_uses_the_selected_model() {
        let r = router(RouterSettings {
            enabled: false,
            ..Default::default()
        });
        let cur = catalog()[0].clone();
        let p: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(Vec::new()));
        let scope = RouteScope::default();
        let route = r
            .route(&query(TaskClass::SimpleEdit, &cur, &p, &scope))
            .unwrap();
        assert_eq!(route.candidates.len(), 1);
        assert_eq!(route.decision.reasons, ["router off"]);
        assert!(r.render(&cur).contains("Model router: off"));
    }
}
