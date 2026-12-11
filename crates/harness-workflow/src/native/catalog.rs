use std::collections::{BTreeMap, BTreeSet, VecDeque};

use harness_core::{HarnessError, Result, Role, Sha256Digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const WORKFLOW_SCHEMA_VERSION: u32 = 1;

/// Verified built-in slash commands in `@earendil-works/pi-coding-agent@0.85.1` (`dist/core/slash-commands.js`).
pub const PI_BUILTIN_COMMANDS: &[&str] = &[
    "settings",
    "model",
    "tree",
    "thinking",
    "scoped-models",
    "export",
    "import",
    "share",
    "copy",
    "name",
    "session",
    "changelog",
    "hotkeys",
    "fork",
    "clone",
    "trust",
    "login",
    "logout",
    "new",
    "compact",
    "resume",
    "reload",
    "quit",
];

pub const CONTROL_SLASH_COMMANDS: &[&str] = &[
    "workflows",
    "workflow-status",
    "workflow-resume",
    "workflow-cancel",
];

const BUILTIN_WORKFLOW_TOMLS: &[(&str, &str)] = &[
    (
        "onboard",
        include_str!("../../../../workflows/builtin/onboard.toml"),
    ),
    (
        "plan",
        include_str!("../../../../workflows/builtin/plan.toml"),
    ),
    (
        "feature",
        include_str!("../../../../workflows/builtin/feature.toml"),
    ),
    (
        "implement",
        include_str!("../../../../workflows/builtin/implement.toml"),
    ),
    (
        "debug",
        include_str!("../../../../workflows/builtin/debug.toml"),
    ),
    (
        "test",
        include_str!("../../../../workflows/builtin/test.toml"),
    ),
    (
        "review",
        include_str!("../../../../workflows/builtin/review.toml"),
    ),
    (
        "review-loop",
        include_str!("../../../../workflows/builtin/review-loop.toml"),
    ),
    (
        "optimize",
        include_str!("../../../../workflows/builtin/optimize.toml"),
    ),
    (
        "refactor",
        include_str!("../../../../workflows/builtin/refactor.toml"),
    ),
    (
        "audit",
        include_str!("../../../../workflows/builtin/audit.toml"),
    ),
    (
        "design",
        include_str!("../../../../workflows/builtin/design.toml"),
    ),
    (
        "sync-project",
        include_str!("../../../../workflows/builtin/sync-project.toml"),
    ),
    (
        "release",
        include_str!("../../../../workflows/builtin/release.toml"),
    ),
    (
        "document",
        include_str!("../../../../workflows/builtin/document.toml"),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum WorkflowPriority {
    P0,
    P1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationClass {
    ReadOnly,
    ScopedLocalWrite,
    TestsOnly,
    DocsOnly,
    ApprovedExternal,
}

impl MutationClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ScopedLocalWrite => "scoped_local_write",
            Self::TestsOnly => "tests_only",
            Self::DocsOnly => "docs_only",
            Self::ApprovedExternal => "approved_external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    Deterministic,
    Subworkflow,
    Approval,
    TaskGraph,
    Verification,
    Specialist,
    Review,
    Benchmark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageCondition {
    ApprovedPlanMissing,
    BlockingFindingsPresent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageOperation {
    InspectRepoState,
    SynthesizeProjectContext,
    VerifyManifestReferences,
    InspectToCreateInputs,
    GeneratePmPlanArtifacts,
    ValidatePlanAndDag,
    AwaitPlanApproval,
    ResolvePlanOrTicket,
    VerifyApprovedPlanRevision,
    DispatchApprovedTickets,
    IntegrateVerifiedChanges,
    VerifyIntegratedRevision,
    ReviewDiffReadOnly,
    ResolveApprovedTicket,
    AcquireIsolatedWorktree,
    ExecuteScopedTicket,
    EvaluateCompletionGate,
    RedactUntrustedDiagnosticInput,
    ReproduceDefect,
    ApplyMinimalScopedFix,
    VerifyRegressionSuite,
    DeriveVerificationScenarios,
    ExecuteIndependentVerification,
    MapVerificationToCriteria,
    PinReviewRevisionAndDiff,
    WriteReviewFindings,
    RepairBlockingFindings,
    EstablishBenchmarkBaseline,
    RunBoundedOptimizationExperiments,
    VerifyBaselineBehavior,
    ApplyBehaviorPreservingRefactor,
    InventoryAuditSurfaces,
    ExecuteSecurityAndArchAudit,
    CollectArchitectureConstraints,
    DraftAdrAndTradeoffs,
    GenerateGithubSyncPreview,
    AwaitExternalSyncApproval,
    ExecuteIdempotentGithubSync,
    VerifyCleanReleaseRevision,
    CompileReleaseReadinessReport,
    InspectCodeAndCatalogDocs,
    WriteValidatedDocumentation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStageSpec {
    pub id: String,
    pub kind: StageKind,
    pub operation: StageOperation,
    pub role: Option<Role>,
    pub workflow: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub condition: Option<StageCondition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDefinition {
    pub schema_version: u32,
    pub id: String,
    pub wf_id: String,
    pub version: String,
    pub command: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub category: String,
    pub priority: WorkflowPriority,
    pub summary: String,
    pub eligible_roles: Vec<Role>,
    pub mutation_class: MutationClass,
    pub argument_hint: String,
    #[serde(default)]
    pub required_inputs: Vec<String>,
    #[serde(default)]
    pub optional_inputs: Vec<String>,
    pub max_repair_rounds: Option<u32>,
    pub max_experiments: Option<u32>,
    #[serde(default)]
    pub required_artifacts: Vec<String>,
    pub stages: Vec<WorkflowStageSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedWorkflowEntry {
    pub definition: WorkflowDefinition,
    pub resolved_command: String,
    pub resolved_aliases: Vec<String>,
    pub manifest_sha256: Sha256Digest,
}

#[derive(Debug, Clone)]
pub struct WorkflowCatalog {
    ordered_ids: Vec<String>,
    by_id: BTreeMap<String, ResolvedWorkflowEntry>,
    command_index: BTreeMap<String, String>,
}

impl WorkflowCatalog {
    pub fn load_embedded_defaults() -> Result<Self> {
        Self::load_from_toml_slices(BUILTIN_WORKFLOW_TOMLS, &BTreeSet::new())
    }

    pub fn load_from_toml_slices(
        slices: &[(&str, &str)],
        existing_external_commands: &BTreeSet<String>,
    ) -> Result<Self> {
        let mut reserved: BTreeSet<String> = PI_BUILTIN_COMMANDS
            .iter()
            .chain(CONTROL_SLASH_COMMANDS.iter())
            .map(|s| (*s).to_string())
            .collect();
        for ext in existing_external_commands {
            reserved.insert(ext.to_ascii_lowercase());
        }

        let mut parsed: Vec<(ResolvedWorkflowEntry, String)> = Vec::with_capacity(slices.len());
        let mut all_ids = BTreeSet::new();

        for (label, raw) in slices {
            let def: WorkflowDefinition = toml::from_str(raw).map_err(|e| {
                HarnessError::Validation(format!("invalid workflow manifest '{label}': {e}"))
            })?;
            validate_single_definition(&def)?;
            if !all_ids.insert(def.id.clone()) {
                return Err(HarnessError::Validation(format!(
                    "duplicate workflow id '{}'",
                    def.id
                )));
            }
            let manifest_sha256 = Sha256Digest::from_bytes(raw.as_bytes());
            parsed.push((
                ResolvedWorkflowEntry {
                    definition: def.clone(),
                    resolved_command: def.command.clone(),
                    resolved_aliases: def.aliases.clone(),
                    manifest_sha256,
                },
                label.to_string(),
            ));
        }

        // Verify cross-workflow subworkflow references & ensure no subworkflow cycles exist.
        let mut sub_edges: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (entry, _) in &parsed {
            let mut deps = Vec::new();
            for st in &entry.definition.stages {
                if let Some(ref target) = st.workflow {
                    if !all_ids.contains(target) {
                        return Err(HarnessError::Validation(format!(
                            "workflow '{}' references unknown subworkflow '{target}'",
                            entry.definition.id
                        )));
                    }
                    deps.push(target.as_str());
                }
            }
            sub_edges.insert(entry.definition.id.as_str(), deps);
        }
        detect_graph_cycle("subworkflow", &sub_edges)?;

        let mut by_id = BTreeMap::new();
        let mut ordered_ids = Vec::new();
        let mut command_index = BTreeMap::new();

        for (mut entry, _label) in parsed {
            let primary = resolve_command_name(
                &entry.definition.command,
                &reserved,
                &command_index,
                &entry.definition.id,
            )?;
            entry.resolved_command = primary.clone();
            command_index.insert(primary.clone(), entry.definition.id.clone());

            let mut resolved_aliases = Vec::with_capacity(entry.definition.aliases.len());
            for alias in &entry.definition.aliases {
                let res_alias =
                    resolve_command_name(alias, &reserved, &command_index, &entry.definition.id)?;
                command_index.insert(res_alias.clone(), entry.definition.id.clone());
                resolved_aliases.push(res_alias);
            }
            entry.resolved_aliases = resolved_aliases;

            ordered_ids.push(entry.definition.id.clone());
            by_id.insert(entry.definition.id.clone(), entry);
        }

        Ok(Self {
            ordered_ids,
            by_id,
            command_index,
        })
    }

    pub fn entries(&self) -> Vec<&ResolvedWorkflowEntry> {
        self.ordered_ids
            .iter()
            .filter_map(|id| self.by_id.get(id))
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<&ResolvedWorkflowEntry> {
        self.by_id.get(id)
    }

    /// Resolves `/cmd`, `cmd`, or `sh:cmd` (or alias) deterministically without LLM calls.
    pub fn resolve_invocation(&self, raw_cmd: &str) -> Result<&ResolvedWorkflowEntry> {
        let trimmed = raw_cmd.trim().trim_start_matches('/').to_ascii_lowercase();
        if trimmed.is_empty() {
            return Err(HarnessError::Validation(
                "empty workflow command name".into(),
            ));
        }
        if let Some(id) = self.command_index.get(&trimmed)
            && let Some(entry) = self.by_id.get(id)
        {
            return Ok(entry);
        }
        if let Some(stripped) = trimmed.strip_prefix("sh:")
            && let Some(entry) = self.by_id.get(stripped)
        {
            return Ok(entry);
        }
        Err(HarnessError::NotFound(format!(
            "unknown bundled workflow command '/{trimmed}'"
        )))
    }

    pub fn is_eligible(&self, id: &str, role: Role) -> bool {
        self.by_id
            .get(id)
            .is_some_and(|e| e.definition.eligible_roles.contains(&role))
    }

    pub fn to_pi_manifest_json(&self, role: Role) -> Value {
        let items: Vec<Value> = self
            .entries()
            .into_iter()
            .map(|entry| {
                let def = &entry.definition;
                let available = def.eligible_roles.contains(&role);
                json!({
                    "id": def.id,
                    "wf_id": def.wf_id,
                    "version": def.version,
                    "command": def.command,
                    "resolved_command": entry.resolved_command,
                    "aliases": def.aliases,
                    "resolved_aliases": entry.resolved_aliases,
                    "category": def.category,
                    "priority": format!("{:?}", def.priority),
                    "summary": def.summary,
                    "eligible_roles": def.eligible_roles,
                    "available_for_role": available,
                    "mutation_class": def.mutation_class.as_str(),
                    "argument_hint": def.argument_hint,
                    "required_inputs": def.required_inputs,
                    "optional_inputs": def.optional_inputs,
                    "max_repair_rounds": def.max_repair_rounds,
                    "max_experiments": def.max_experiments,
                    "required_artifacts": def.required_artifacts,
                    "stages": def.stages.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                    "manifest_sha256": entry.manifest_sha256,
                })
            })
            .collect();

        json!({
            "schema_version": WORKFLOW_SCHEMA_VERSION,
            "role": role,
            "control_commands": CONTROL_SLASH_COMMANDS,
            "workflows": items,
        })
    }

    /// Generates authoritative Markdown reference documentation directly from the catalog.
    pub fn render_markdown_reference(&self) -> String {
        let mut out = String::from(
            "# OhMyFAVE Bundled Engineering Workflows\n\n\
             Generated deterministically from `WorkflowCatalog::load_embedded_defaults()` (`workflows/builtin/*.toml`).\n\n\
             | WF ID | Command | Priority | Mutation | Eligible Roles | Summary | Stages | Required Artifacts |\n\
             |---|---|---|---|---|---|---|---|\n",
        );
        for entry in self.entries() {
            let def = &entry.definition;
            let cmd = if entry.resolved_aliases.is_empty() {
                format!("`/{} {}`", entry.resolved_command, def.argument_hint)
            } else {
                format!(
                    "`/{} {}` (alias: `/{}`)",
                    entry.resolved_command,
                    def.argument_hint,
                    entry.resolved_aliases.join("`, `/")
                )
            };
            let roles = def
                .eligible_roles
                .iter()
                .map(|r| r.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let stages = def
                .stages
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            let arts = if def.required_artifacts.is_empty() {
                "-".into()
            } else {
                def.required_artifacts.join(", ")
            };
            out.push_str(&format!(
                "| {} | {} | {:?} | `{}` | {} | {} | {} | {} |\n",
                def.wf_id,
                cmd,
                def.priority,
                def.mutation_class.as_str(),
                roles,
                def.summary,
                stages,
                arts
            ));
        }
        out.push_str("\n## Run Control Commands\n\n");
        out.push_str("- `/workflows [search]`: browse workflow catalog and prefill editor without auto-executing\n");
        out.push_str("- `/workflow-status [run-id]`: inspect persisted workflow run stage states and artifacts\n");
        out.push_str("- `/workflow-resume <run-id>`: re-verify workspace state and resume interrupted/paused workflow\n");
        out.push_str("- `/workflow-cancel <run-id>`: cancel active workflow and record terminal cancellation state\n");
        out
    }
}

/// Validates and sanitizes raw CLI/slash arguments cleanly without shell interpretation.
pub fn validate_workflow_args(raw: &str) -> Result<String> {
    if raw.contains('\0') || raw.contains('\u{001b}') {
        return Err(HarnessError::Validation(
            "workflow arguments contain forbidden NUL or escape control bytes".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.len() > 2048 {
        return Err(HarnessError::Validation(format!(
            "workflow argument length {} exceeds max 2048 chars",
            trimmed.len()
        )));
    }
    if trimmed.contains("../")
        || trimmed.contains("..\\")
        || trimmed.split(['/', '\\', ' ']).any(|seg| seg == "..")
    {
        return Err(HarnessError::Validation(
            "workflow arguments contain forbidden path traversal segment '..'".into(),
        ));
    }
    if trimmed.contains("$(")
        || trimmed.contains("&&")
        || trimmed.contains("||")
        || trimmed.contains('`')
        || trimmed.contains("; ")
    {
        return Err(HarnessError::Validation(
            "workflow arguments contain forbidden shell meta-syntax".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn resolve_command_name(
    raw: &str,
    reserved: &BTreeSet<String>,
    existing: &BTreeMap<String, String>,
    owner_id: &str,
) -> Result<String> {
    let lower = raw.trim().to_ascii_lowercase();
    validate_command_slug(&lower)?;
    if existing.contains_key(&lower) {
        return Err(HarnessError::StateConflict(format!(
            "ambiguous duplicate workflow command '/{lower}' declared by '{owner_id}'"
        )));
    }
    if reserved.contains(&lower) {
        let namespaced = format!("sh:{lower}");
        if existing.contains_key(&namespaced) || reserved.contains(&namespaced) {
            return Err(HarnessError::StateConflict(format!(
                "command '/{lower}' and fallback '/{namespaced}' both collide"
            )));
        }
        return Ok(namespaced);
    }
    Ok(lower)
}

fn validate_command_slug(cmd: &str) -> Result<()> {
    if cmd.is_empty() || cmd.len() > 48 {
        return Err(HarnessError::Validation(format!(
            "command name '{cmd}' length invalid"
        )));
    }
    if !cmd
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(HarnessError::Validation(format!(
            "command name '{cmd}' must use lowercase ASCII letters, digits, or '-'"
        )));
    }
    Ok(())
}

fn validate_single_definition(def: &WorkflowDefinition) -> Result<()> {
    if def.schema_version != WORKFLOW_SCHEMA_VERSION {
        return Err(HarnessError::Validation(format!(
            "unsupported workflow '{}' schema_version {} (expected {WORKFLOW_SCHEMA_VERSION})",
            def.id, def.schema_version
        )));
    }
    validate_command_slug(&def.command)?;
    if def.eligible_roles.is_empty() {
        return Err(HarnessError::Validation(format!(
            "workflow '{}' must declare at least one eligible_role",
            def.id
        )));
    }
    if def.summary.trim().is_empty() || def.stages.is_empty() {
        return Err(HarnessError::Validation(format!(
            "workflow '{}' must declare non-empty summary and stages",
            def.id
        )));
    }
    if def.id == "review-loop" && def.max_repair_rounds.unwrap_or(0) == 0 {
        return Err(HarnessError::Validation(
            "review-loop must declare bounded max_repair_rounds >= 1".into(),
        ));
    }
    if def.id == "optimize" && def.max_experiments.unwrap_or(0) == 0 {
        return Err(HarnessError::Validation(
            "optimize must declare bounded max_experiments >= 1".into(),
        ));
    }
    if matches!(def.max_repair_rounds, Some(r) if r > 10)
        || matches!(def.max_experiments, Some(e) if e > 25)
    {
        return Err(HarnessError::Validation(format!(
            "workflow '{}' exceeds maximum safety loop cap",
            def.id
        )));
    }

    let mut stage_ids = BTreeSet::new();
    for st in &def.stages {
        if !stage_ids.insert(st.id.as_str()) {
            return Err(HarnessError::Validation(format!(
                "workflow '{}' declares duplicate stage '{}'",
                def.id, st.id
            )));
        }
        if st.kind == StageKind::Subworkflow && st.workflow.is_none() {
            return Err(HarnessError::Validation(format!(
                "workflow '{}' subworkflow stage '{}' missing target workflow field",
                def.id, st.id
            )));
        }
    }

    let mut edges: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for st in &def.stages {
        for dep in &st.depends_on {
            if !stage_ids.contains(dep.as_str()) {
                return Err(HarnessError::Validation(format!(
                    "workflow '{}' stage '{}' depends on unknown stage '{dep}'",
                    def.id, st.id
                )));
            }
        }
        edges.insert(
            st.id.as_str(),
            st.depends_on.iter().map(String::as_str).collect(),
        );
    }
    detect_graph_cycle(&def.id, &edges)
}

fn detect_graph_cycle<'a>(
    label: &str,
    deps_by_node: &BTreeMap<&'a str, Vec<&'a str>>,
) -> Result<()> {
    let mut indegree: BTreeMap<&str, usize> = deps_by_node.keys().map(|k| (*k, 0)).collect();
    let mut rev: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (node, deps) in deps_by_node {
        for dep in deps {
            *indegree.entry(*node).or_default() += 1;
            rev.entry(*dep).or_default().push(*node);
        }
    }
    let mut q: VecDeque<&str> = indegree
        .iter()
        .filter_map(|(k, v)| (*v == 0).then_some(*k))
        .collect();
    let mut visited = 0usize;
    while let Some(curr) = q.pop_front() {
        visited += 1;
        if let Some(nexts) = rev.get(curr) {
            for next in nexts {
                if let Some(cnt) = indegree.get_mut(next) {
                    *cnt -= 1;
                    if *cnt == 0 {
                        q.push_back(*next);
                    }
                }
            }
        }
    }
    if visited != deps_by_node.len() {
        return Err(HarnessError::Validation(format!(
            "cycle detected in workflow graph '{label}'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_15_workflow_catalog_loads_validates_and_has_zero_builtin_collisions() {
        let cat = WorkflowCatalog::load_embedded_defaults().expect("embedded catalog valid");
        let entries = cat.entries();
        assert_eq!(entries.len(), 15);

        for entry in entries {
            assert_eq!(
                entry.resolved_command, entry.definition.command,
                "built-in collision unexpected on {}",
                entry.definition.id
            );
        }

        // Alias resolution without any LLM call.
        assert_eq!(
            cat.resolve_invocation("/fix").unwrap().definition.id,
            "debug"
        );
        assert_eq!(
            cat.resolve_invocation("ship").unwrap().definition.id,
            "release"
        );
        assert!(cat.is_eligible("plan", Role::ProjectManager));
        assert!(!cat.is_eligible("plan", Role::BackEnd));
        assert!(!cat.is_eligible("sync-project", Role::FrontEnd));

        let md = cat.render_markdown_reference();
        assert!(md.contains("WF-01"));
        assert!(md.contains("WF-15"));
    }

    #[test]
    fn catalog_rejects_cycles_unbounded_loops_bad_roles_versions_and_resolves_external_collisions()
    {
        let cyclic = r#"
schema_version = 1
id = "bad"
wf_id = "WF-99"
version = "1.0.0"
command = "bad"
category = "quality"
priority = "P0"
summary = "cyclic"
eligible_roles = ["god-mode"]
mutation_class = "read_only"
argument_hint = ""
[[stages]]
id = "a"
kind = "deterministic"
operation = "inspect_repo_state"
depends_on = ["b"]
[[stages]]
id = "b"
kind = "deterministic"
operation = "inspect_repo_state"
depends_on = ["a"]
"#;
        assert!(
            WorkflowCatalog::load_from_toml_slices(&[("bad", cyclic)], &BTreeSet::new()).is_err()
        );

        let unbounded_loop = BUILTIN_WORKFLOW_TOMLS[7]
            .1
            .replace("max_repair_rounds = 3", "max_repair_rounds = 0");
        assert!(
            WorkflowCatalog::load_from_toml_slices(
                &[("review-loop", &unbounded_loop)],
                &BTreeSet::new()
            )
            .is_err()
        );

        let bad_role = BUILTIN_WORKFLOW_TOMLS[0]
            .1
            .replace("\"god-mode\"", "\"root-admin\"");
        assert!(
            WorkflowCatalog::load_from_toml_slices(&[("bad-role", &bad_role)], &BTreeSet::new())
                .is_err()
        );

        let bad_version = BUILTIN_WORKFLOW_TOMLS[0]
            .1
            .replace("schema_version = 1", "schema_version = 99");
        assert!(
            WorkflowCatalog::load_from_toml_slices(&[("bad-ver", &bad_version)], &BTreeSet::new())
                .is_err()
        );

        // Collision with an already-installed external extension command resolves cleanly to `sh:<name>`.
        let external = BTreeSet::from(["plan".to_string()]);
        let cat =
            WorkflowCatalog::load_from_toml_slices(BUILTIN_WORKFLOW_TOMLS, &external).unwrap();
        assert_eq!(cat.get("plan").unwrap().resolved_command, "sh:plan");
        assert_eq!(
            cat.resolve_invocation("sh:plan").unwrap().definition.id,
            "plan"
        );

        assert!(validate_workflow_args("ok arg").is_ok());
        assert!(validate_workflow_args("bad\0arg").is_err());
    }
}
