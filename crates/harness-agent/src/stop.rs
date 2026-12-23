//! Stop controller: notices when a run is going nowhere and ends it on
//! evidence instead of letting it burn turns and money.
//!
//! Signals, each with a warning first and a stop or block after:
//!
//! | Signal | Warning | Then |
//! |---|---|---|
//! | Same tool call, same result | 2nd time | 3rd call is blocked (2nd for a call that failed the same way twice, such as an identical failed patch) |
//! | Blocked calls the model keeps making | | 3 blocks end the run |
//! | No progress (no new file read or changed, check run, plan step or distinct call) | after `noProgressTurns` tool turns | twice that ends the run |
//! | Same reply text without new action | 3rd time | 5th ends the run |
//! | Consecutive tool errors | `maxConsecutiveErrors` | twice that ends the run |
//! | Token, cost or time budget | 80% used | 100% ends the run |
//!
//! It also reads the final reply for claims ("all tests pass", "fixed",
//! "selesai") and compares them with the recorded evidence: a claim that
//! tests pass needs a passing test run after the last change. A claim
//! without evidence is reported as a contradiction in the run's completion.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;
use std::time::Instant;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::TaskState;
use crate::types::Usage;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StopSettings {
    pub enabled: bool,
    /// Identical results before a repeated call is blocked.
    pub repeat_block: u32,
    /// Identical failures before a repeated failing call is blocked.
    pub failed_repeat_block: u32,
    pub no_progress_turns: u32,
    pub repeated_text_warn: u32,
    pub repeated_text_halt: u32,
    pub max_consecutive_errors: u32,
    /// Run budget: total tokens (including subagents).
    pub max_tokens: Option<u64>,
    /// Run budget: cost in USD from the model's prices.
    pub max_cost_usd: Option<f64>,
    /// Run budget: wall-clock seconds.
    pub max_wall_secs: Option<u64>,
    /// Warn at this fraction of a budget.
    pub warn_ratio: f64,
    /// Provider retries (rate limits, overload, network) allowed per run.
    pub max_run_retries: u32,
}

impl Default for StopSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            repeat_block: 3,
            failed_repeat_block: 2,
            no_progress_turns: 8,
            repeated_text_warn: 3,
            repeated_text_halt: 5,
            max_consecutive_errors: 6,
            max_tokens: None,
            max_cost_usd: None,
            max_wall_secs: None,
            warn_ratio: 0.8,
            max_run_retries: 10,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HaltKind {
    RepeatedCalls,
    NoProgress,
    RepeatedText,
    ConsecutiveErrors,
    ExcessiveRetries,
    Budget,
}

impl HaltKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepeatedCalls => "repeated_calls",
            Self::NoProgress => "no_progress",
            Self::RepeatedText => "repeated_text",
            Self::ConsecutiveErrors => "consecutive_errors",
            Self::ExcessiveRetries => "excessive_retries",
            Self::Budget => "budget",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Halt {
    pub kind: HaltKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallCheck {
    Allow,
    Block(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TurnCheck {
    Continue,
    Warn(String),
    Halt(Halt),
}

#[derive(Debug, Default, Clone)]
struct CallHist {
    streak: u32,
    last_hash: u64,
    last_error: bool,
    first_line: String,
    blocked: u32,
}

/// Tools that are meant to be called repeatedly.
const EXEMPT: &[&str] = &["plan", "todo", "tool_search", "jobs", "recall"];

fn h64(v: impl Hash) -> u64 {
    let mut s = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut s);
    s.finish()
}

/// Canonical key of a call: tool name and arguments (serde_json maps are sorted).
pub fn call_key(name: &str, args: &Value) -> String {
    format!("{name}:{}", serde_json::to_string(args).unwrap_or_default())
}

fn normalize_text(t: &str) -> String {
    t.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug)]
pub struct StopController {
    cfg: StopSettings,
    started: Instant,
    calls: HashMap<String, CallHist>,
    consecutive_errors: u32,
    texts: HashMap<u64, u32>,
    last_fingerprint: Option<u64>,
    turns_without_progress: u32,
    warned: HashSet<String>,
    blocked_total: u32,
    /// Every detection, for traces.
    pub log: Vec<String>,
    /// Calls made in the current turn that repeated an earlier identical one.
    turn_repeats: u32,
    turn_calls: u32,
    retries: u32,
}

impl StopController {
    pub fn new(cfg: StopSettings) -> Self {
        Self {
            cfg,
            started: Instant::now(),
            calls: HashMap::new(),
            consecutive_errors: 0,
            texts: HashMap::new(),
            last_fingerprint: None,
            turns_without_progress: 0,
            warned: HashSet::new(),
            blocked_total: 0,
            log: Vec::new(),
            turn_repeats: 0,
            turn_calls: 0,
            retries: 0,
        }
    }

    /// Counts provider retries made for one model request.
    pub fn record_retries(&mut self, n: u32) {
        self.retries += n;
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    pub fn distinct_calls(&self) -> usize {
        self.calls.len()
    }

    fn warn_once(&mut self, key: &str) -> bool {
        self.warned.insert(key.to_string())
    }

    /// Before a call runs: blocks a call that already returned the same
    /// result too many times.
    pub fn before_call(&mut self, name: &str, args: &Value) -> CallCheck {
        if !self.cfg.enabled || EXEMPT.contains(&name) {
            return CallCheck::Allow;
        }
        let key = call_key(name, args);
        let Some(h) = self.calls.get_mut(&key) else {
            return CallCheck::Allow;
        };
        let limit = if h.last_error {
            self.cfg.failed_repeat_block
        } else {
            self.cfg.repeat_block
        };
        if h.streak < limit.max(1) {
            return CallCheck::Allow;
        }
        h.blocked += 1;
        self.blocked_total += 1;
        self.consecutive_errors += 1;
        let what = if h.last_error {
            format!(
                "it failed the same way {} times: {}",
                h.streak, h.first_line
            )
        } else {
            format!("it returned the same result {} times", h.streak)
        };
        let msg = format!(
            "Blocked by loop detection: this exact {name} call was not run again because {what}. Repeating it cannot give a different answer. Change the arguments (re-read the file, fix the oldText, try another approach), or stop and report what blocks you."
        );
        self.log.push(format!("blocked {name}"));
        CallCheck::Block(msg)
    }

    /// After a call ran. Returns a note to add to its result, if any.
    pub fn after_call(
        &mut self,
        name: &str,
        args: &Value,
        text: &str,
        is_error: bool,
    ) -> Option<String> {
        if !self.cfg.enabled {
            return None;
        }
        self.turn_calls += 1;
        if is_error {
            self.consecutive_errors += 1;
        } else {
            self.consecutive_errors = 0;
        }
        if EXEMPT.contains(&name) {
            return None;
        }
        let key = call_key(name, args);
        let hash = h64((is_error, text));
        let h = self.calls.entry(key).or_default();
        if h.streak > 0 && h.last_hash == hash {
            h.streak += 1;
            self.turn_repeats += 1;
        } else {
            h.streak = 1;
        }
        h.last_hash = hash;
        h.last_error = is_error;
        h.first_line = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(160)
            .collect();
        if h.streak == 2 {
            self.log.push(format!("repeat warning {name}"));
            return Some(if is_error {
                format!(
                    "[Loop check: you made this exact {name} call twice and it failed the same way both times. It will be blocked if you repeat it. Re-read the file or change your approach.]"
                )
            } else {
                format!(
                    "[Loop check: this {name} call and its result are identical to an earlier one. You already have this information; use it instead of repeating the call.]"
                )
            });
        }
        None
    }

    /// After a turn. `fingerprint` summarizes the task state, so a change
    /// means the run made progress.
    pub fn after_turn(
        &mut self,
        text: &str,
        had_calls: bool,
        usage: &Usage,
        fingerprint: u64,
    ) -> TurnCheck {
        if !self.cfg.enabled {
            return TurnCheck::Continue;
        }
        let repeats = self.turn_repeats;
        let calls = self.turn_calls;
        self.turn_repeats = 0;
        self.turn_calls = 0;
        // Budget.
        let mut ratios: Vec<(&str, f64, String)> = Vec::new();
        if let Some(max) = self.cfg.max_tokens.filter(|m| *m > 0) {
            ratios.push((
                "tokens",
                usage.total_tokens as f64 / max as f64,
                format!("{} of {max} tokens", usage.total_tokens),
            ));
        }
        if let Some(max) = self.cfg.max_cost_usd.filter(|m| *m > 0.0) {
            ratios.push((
                "cost",
                usage.cost.total / max,
                format!("${:.4} of ${max:.2}", usage.cost.total),
            ));
        }
        if let Some(max) = self.cfg.max_wall_secs.filter(|m| *m > 0) {
            let s = self.started.elapsed().as_secs_f64();
            ratios.push(("time", s / max as f64, format!("{s:.0} s of {max} s")));
        }
        if let Some((what, _, detail)) = ratios.iter().find(|r| r.1 >= 1.0) {
            self.log.push(format!("budget {what}"));
            return TurnCheck::Halt(Halt {
                kind: HaltKind::Budget,
                detail: format!("{what} budget used up ({detail})"),
            });
        }
        if let Some((what, r, detail)) = ratios.iter().find(|r| r.1 >= self.cfg.warn_ratio)
            && self.warn_once(&format!("budget-{what}"))
        {
            return TurnCheck::Warn(format!(
                "{:.0}% of the {what} budget is used ({detail}). Wrap up: finish the current step, verify it, and report what is done and what is left.",
                r * 100.0
            ));
        }
        if self.retries > self.cfg.max_run_retries {
            return TurnCheck::Halt(Halt {
                kind: HaltKind::ExcessiveRetries,
                detail: format!(
                    "{} provider retries in this run (limit {})",
                    self.retries, self.cfg.max_run_retries
                ),
            });
        }
        // Blocked calls the model keeps making.
        if self.blocked_total >= 3 {
            return TurnCheck::Halt(Halt {
                kind: HaltKind::RepeatedCalls,
                detail: format!(
                    "{} repeated calls were blocked and the model kept repeating them",
                    self.blocked_total
                ),
            });
        }
        // Consecutive errors.
        let max_err = self.cfg.max_consecutive_errors.max(1);
        if self.consecutive_errors >= max_err * 2 {
            return TurnCheck::Halt(Halt {
                kind: HaltKind::ConsecutiveErrors,
                detail: format!("{} tool calls in a row failed", self.consecutive_errors),
            });
        }
        if self.consecutive_errors >= max_err && self.warn_once("errors") {
            return TurnCheck::Warn(format!(
                "The last {} tool calls failed. Stop and reconsider: re-read the relevant files, check the error messages, and change approach, or report what blocks you.",
                self.consecutive_errors
            ));
        }
        // Same reply without new action.
        let norm = normalize_text(text);
        let all_repeated = calls > 0 && repeats == calls;
        if norm.len() >= 12 && (!had_calls || all_repeated) {
            let n = self.texts.entry(h64(&norm)).or_default();
            *n += 1;
            let n = *n;
            if n >= self.cfg.repeated_text_halt.max(2) {
                return TurnCheck::Halt(Halt {
                    kind: HaltKind::RepeatedText,
                    detail: format!("the model gave the same reply {n} times without new action"),
                });
            }
            if n >= self.cfg.repeated_text_warn.max(2)
                && self.warn_once(&format!("text-{}", h64(&norm)))
            {
                return TurnCheck::Warn(
                    "You have given this same reply several times without doing anything new. Take a concrete different action, or state clearly that you are blocked and why.".into(),
                );
            }
        }
        // Progress.
        if had_calls {
            let fp = h64((fingerprint, self.calls.len()));
            if self.last_fingerprint == Some(fp) {
                self.turns_without_progress += 1;
            } else {
                self.turns_without_progress = 0;
                self.last_fingerprint = Some(fp);
            }
            let limit = self.cfg.no_progress_turns.max(1);
            if self.turns_without_progress >= limit * 2 {
                return TurnCheck::Halt(Halt {
                    kind: HaltKind::NoProgress,
                    detail: format!(
                        "{} tool turns without progress (no new file, change, check or plan update)",
                        self.turns_without_progress
                    ),
                });
            }
            if self.turns_without_progress >= limit && self.warn_once("progress") {
                return TurnCheck::Warn(format!(
                    "{} tool turns in a row changed nothing (no new file read or changed, no check run, no plan update). Decide: make the change, run the check, update the plan, or report that you are blocked.",
                    self.turns_without_progress
                ));
            }
        }
        TurnCheck::Continue
    }
}

/// Summarizes the parts of the task state that show progress.
pub fn fingerprint(st: &TaskState) -> u64 {
    let steps: Vec<(String, String)> = st
        .steps
        .iter()
        .map(|s| (s.task.clone(), format!("{:?}", s.status)))
        .collect();
    let crit: Vec<String> = st
        .acceptance
        .iter()
        .map(|c| format!("{:?}", c.status))
        .collect();
    h64((
        st.files_read.len(),
        st.files_modified.len(),
        st.edit_count,
        st.checks.len(),
        steps,
        crit,
        st.decisions.len(),
        st.issues.len(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Claim {
    TestsPass,
    BuildPasses,
    Done,
}

fn claim_res() -> &'static [(Claim, Regex)] {
    static R: OnceLock<Vec<(Claim, Regex)>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |s: &str| Regex::new(&format!("(?i){s}")).expect("claim pattern");
        vec![
            (
                Claim::TestsPass,
                r(r"\b(?:all |the )?(?:unit |integration )?tests? (?:now |all )?(?:pass(?:es|ed)?|are (?:now )?passing|succeed(?:ed)?|(?:are |is )?green)\b|\b(?:semua )?(?:tes|test|pengujian) (?:sudah |telah )?(?:lulus|berhasil)\b"),
            ),
            (
                Claim::BuildPasses,
                r(r"\b(?:it |the (?:project|code) )?(?:builds|compiles) (?:cleanly|successfully|fine|without errors)\b|\bno (?:compile|compiler|type|build) errors\b|\b(?:build|type ?check|cargo check|tsc) (?:passes|passed|succeeds|is clean)\b"),
            ),
            (
                Claim::Done,
                r(r"\b(?:is |are |now |has been |have been |all )?(?:fixed|done|completed?|resolved|implemented|finished)\b|\b(?:sudah |telah )?(?:selesai|diperbaiki|berhasil diperbaiki)\b"),
            ),
        ]
    })
}

/// What a reply claims. Negated phrases ("not fixed", "belum selesai",
/// "still failing") are ignored.
pub fn claims(text: &str) -> Vec<Claim> {
    let mut out = Vec::new();
    for (c, re) in claim_res() {
        let hit = re.find_iter(text).any(|m| {
            let before = text[..m.start()].to_lowercase();
            let window: String = before
                .chars()
                .rev()
                .take(14)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            !(window.contains("not ")
                || window.contains("n't ")
                || window.contains("belum ")
                || window.contains("tidak ")
                || window.contains("never "))
        });
        if hit && !out.contains(c) {
            out.push(*c);
        }
    }
    out
}

/// The reply admits limits ("not verified", "could not run the tests").
pub fn hedged(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(?:not (?:been )?(?:verified|tested|checked|run)|unverified|could(?:n't| not) (?:verify|test|run|check)|can(?:'t|not) (?:verify|test|run)|no tests? (?:exist|found|available|cover)|without (?:running|tests)|untested|belum (?:diverifikasi|dites|diuji)|tidak (?:bisa|dapat) (?:diverifikasi|diuji|menjalankan))")
            .expect("hedge pattern")
    })
    .is_match(text)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Contradiction {
    pub claim: Claim,
    pub detail: String,
    /// A factual claim about checks that did not happen or failed; worth
    /// one correction round.
    pub severe: bool,
}

/// Claims in `text` that the recorded evidence does not support.
pub fn contradictions(text: &str, st: &TaskState) -> Vec<Contradiction> {
    let found = claims(text);
    let hedge = hedged(text);
    let fresh = |kinds: &[&str]| {
        st.checks
            .iter()
            .rev()
            .find(|c| kinds.contains(&c.kind.as_str()) && c.edits_at == st.edit_count)
    };
    let mut out = Vec::new();
    let mut push = |claim: Claim, detail: String, severe: bool| {
        out.push(Contradiction {
            claim,
            detail,
            severe,
        })
    };
    for c in found {
        match c {
            Claim::TestsPass => match fresh(&["test", "verify"]) {
                Some(r) if r.passed => {}
                Some(r) => push(
                    c,
                    format!(
                        "says tests pass, but the last test run failed ({}: {})",
                        r.command, r.summary
                    ),
                    true,
                ),
                None if st.checks.iter().any(|c| c.kind == "test") => push(
                    c,
                    "says tests pass, but no tests ran after the last change".into(),
                    true,
                ),
                None => push(c, "says tests pass, but no tests were run".into(), true),
            },
            Claim::BuildPasses => match fresh(&["diagnostics", "verify", "test"]) {
                Some(r) if r.passed => {}
                Some(r) => push(
                    c,
                    format!(
                        "says the build passes, but the last check failed ({}: {})",
                        r.command, r.summary
                    ),
                    true,
                ),
                None => push(
                    c,
                    "says the build passes, but no check ran after the last change".into(),
                    true,
                ),
            },
            Claim::Done if st.edit_count > 0 && !hedge => {
                let last = st.checks.iter().rev().find(|c| c.edits_at == st.edit_count);
                match last {
                    Some(r) if !r.passed => push(
                        c,
                        format!(
                            "says the work is done, but the last check after the change failed ({}: {})",
                            r.command, r.summary
                        ),
                        true,
                    ),
                    Some(_) => {}
                    None => push(
                        c,
                        "says the work is done, but nothing verified it after the last change"
                            .into(),
                        false,
                    ),
                }
            }
            Claim::Done => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repeated_calls_warn_then_block_and_failed_patches_block_sooner() {
        let mut c = StopController::new(StopSettings::default());
        let a = json!({"path": "a.rs"});
        assert_eq!(c.before_call("read", &a), CallCheck::Allow);
        assert_eq!(c.after_call("read", &a, "same", false), None);
        assert_eq!(c.before_call("read", &a), CallCheck::Allow);
        assert!(
            c.after_call("read", &a, "same", false)
                .unwrap()
                .contains("identical to an earlier one")
        );
        assert_eq!(c.before_call("read", &a), CallCheck::Allow);
        c.after_call("read", &a, "same", false);
        assert!(
            matches!(c.before_call("read", &a), CallCheck::Block(m) if m.contains("returned the same result 3 times"))
        );
        // A different result resets the streak.
        let b = json!({"path": "b.rs"});
        c.after_call("read", &b, "v1", false);
        c.after_call("read", &b, "v2", false);
        assert_eq!(c.before_call("read", &b), CallCheck::Allow);
        // Identical failed patch: blocked on the third attempt.
        let e = json!({"path": "a.rs", "oldText": "x", "newText": "y"});
        c.after_call(
            "edit",
            &e,
            "No changes made to a.rs: oldText not found in file.",
            true,
        );
        assert!(
            c.after_call(
                "edit",
                &e,
                "No changes made to a.rs: oldText not found in file.",
                true
            )
            .unwrap()
            .contains("failed the same way both times")
        );
        assert!(
            matches!(c.before_call("edit", &e), CallCheck::Block(m) if m.contains("failed the same way 2 times: No changes made"))
        );
        // Exempt tools are never blocked.
        for _ in 0..5 {
            c.after_call(
                "jobs",
                &json!({"action": "output", "id": 1}),
                "(no new output)",
                false,
            );
        }
        assert_eq!(
            c.before_call("jobs", &json!({"action": "output", "id": 1})),
            CallCheck::Allow
        );
    }

    #[test]
    fn turn_checks_errors_text_progress_blocks_and_budget() {
        let u = Usage::default();
        let mut c = StopController::new(StopSettings {
            max_consecutive_errors: 2,
            ..Default::default()
        });
        for i in 0..2 {
            c.after_call("bash", &json!({"command": format!("x{i}")}), "boom", true);
        }
        assert!(
            matches!(c.after_turn("", true, &u, 1), TurnCheck::Warn(m) if m.contains("last 2 tool calls failed"))
        );
        for i in 2..4 {
            c.after_call("bash", &json!({"command": format!("x{i}")}), "boom", true);
        }
        assert!(
            matches!(c.after_turn("", true, &u, 2), TurnCheck::Halt(h) if h.kind == HaltKind::ConsecutiveErrors)
        );

        let mut c = StopController::new(StopSettings::default());
        let got: Vec<bool> = (1..=4)
            .map(|_| {
                matches!(
                    c.after_turn("Fixed, the bug is resolved now.", false, &u, 0),
                    TurnCheck::Warn(_)
                )
            })
            .collect();
        assert_eq!(
            got,
            [false, false, true, false],
            "warned once, at the third repeat"
        );
        assert!(
            matches!(c.after_turn("fixed — the bug is resolved now!", false, &u, 0), TurnCheck::Halt(h) if h.kind == HaltKind::RepeatedText)
        );

        let mut c = StopController::new(StopSettings {
            no_progress_turns: 2,
            ..Default::default()
        });
        c.after_call("read", &json!({"path": "a"}), "x", false);
        assert_eq!(c.after_turn("", true, &u, 7), TurnCheck::Continue);
        assert_eq!(c.after_turn("", true, &u, 7), TurnCheck::Continue);
        assert!(
            matches!(c.after_turn("", true, &u, 7), TurnCheck::Warn(m) if m.contains("changed nothing"))
        );
        assert_eq!(c.after_turn("", true, &u, 7), TurnCheck::Continue);
        assert!(
            matches!(c.after_turn("", true, &u, 7), TurnCheck::Halt(h) if h.kind == HaltKind::NoProgress)
        );

        let mut c = StopController::new(StopSettings::default());
        let a = json!({"path": "a"});
        for _ in 0..3 {
            c.after_call("read", &a, "same", false);
        }
        for _ in 0..3 {
            let _ = c.before_call("read", &a);
        }
        assert!(
            matches!(c.after_turn("", true, &u, 1), TurnCheck::Halt(h) if h.kind == HaltKind::RepeatedCalls)
        );

        let mut c = StopController::new(StopSettings {
            max_tokens: Some(1000),
            max_cost_usd: Some(1.0),
            ..Default::default()
        });
        let mut u = Usage {
            total_tokens: 850,
            ..Default::default()
        };
        assert!(
            matches!(c.after_turn("", true, &u, 1), TurnCheck::Warn(m) if m.starts_with("85% of the tokens budget"))
        );
        assert_eq!(
            c.after_turn("", true, &u, 2),
            TurnCheck::Continue,
            "warned once"
        );
        u.cost.total = 1.2;
        assert!(
            matches!(c.after_turn("", true, &u, 3), TurnCheck::Halt(h) if h.kind == HaltKind::Budget && h.detail.starts_with("cost budget used up"))
        );
        let mut r = StopController::new(StopSettings {
            max_run_retries: 3,
            ..Default::default()
        });
        r.record_retries(2);
        assert_eq!(
            r.after_turn("", true, &Usage::default(), 1),
            TurnCheck::Continue
        );
        r.record_retries(2);
        assert!(
            matches!(r.after_turn("", true, &Usage::default(), 2), TurnCheck::Halt(h) if h.kind == HaltKind::ExcessiveRetries)
        );
        let mut off = StopController::new(StopSettings {
            enabled: false,
            ..Default::default()
        });
        for _ in 0..5 {
            off.after_call("read", &a, "same", false);
        }
        assert_eq!(off.before_call("read", &a), CallCheck::Allow);
    }

    #[test]
    fn claims_and_contradictions() {
        assert_eq!(
            claims("Fixed the bug. All tests pass now."),
            [Claim::TestsPass, Claim::Done]
        );
        assert_eq!(
            claims("The build passes and there are no type errors."),
            [Claim::BuildPasses]
        );
        assert_eq!(
            claims("Sudah diperbaiki, semua test lulus."),
            [Claim::TestsPass, Claim::Done]
        );
        assert!(
            claims("It is not fixed yet; tests are still failing.").is_empty(),
            "{:?}",
            claims("It is not fixed yet; tests are still failing.")
        );
        assert!(claims("Belum selesai.").is_empty());
        assert!(claims("I read the file; the handler checks the token.").is_empty());
        let d = |text: &str, st: &TaskState| {
            contradictions(text, st)
                .into_iter()
                .map(|c| (c.detail, c.severe))
                .collect::<Vec<_>>()
        };
        let mut st = TaskState::default();
        assert_eq!(
            d("All tests pass.", &st),
            [("says tests pass, but no tests were run".to_string(), true)]
        );
        assert!(d("Done.", &st).is_empty(), "no changes, nothing to verify");
        st.record_edit(&["a.rs".into()]);
        assert_eq!(
            d("Implemented it.", &st),
            [(
                "says the work is done, but nothing verified it after the last change".to_string(),
                false
            )]
        );
        assert!(
            d("Implemented it, but I could not run the tests here.", &st).is_empty(),
            "an honest caveat is not a contradiction"
        );
        st.record_check("test", "cargo test", false, "1 failed");
        assert_eq!(
            d("All tests pass.", &st),
            [(
                "says tests pass, but the last test run failed (cargo test: 1 failed)".to_string(),
                true
            )]
        );
        assert_eq!(d("Fixed.", &st), [("says the work is done, but the last check after the change failed (cargo test: 1 failed)".to_string(), true)]);
        st.record_check("test", "cargo test", true, "ok");
        assert!(d("Fixed. All tests pass.", &st).is_empty());
        st.record_edit(&["b.rs".into()]);
        assert_eq!(
            d("All tests pass.", &st),
            [(
                "says tests pass, but no tests ran after the last change".to_string(),
                true
            )]
        );
        assert_eq!(
            d("It compiles cleanly.", &st),
            [(
                "says the build passes, but no check ran after the last change".to_string(),
                true
            )]
        );
    }
}
