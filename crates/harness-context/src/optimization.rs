use std::collections::{BTreeMap, BTreeSet};

use harness_core::{Capability, HarnessError, Result, Role, Sha256Digest};
use harness_policy::RoleProfile;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogToolSchema {
    pub server_id: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub required_capability: Capability,
    pub allowed_roles: BTreeSet<Role>,
    pub is_frequent: bool,
    pub tags: Vec<String>,
}

impl CatalogToolSchema {
    pub fn estimated_schema_tokens(&self) -> usize {
        let serialized = json!({
            "name": self.name,
            "description": self.description,
            "parameters": self.input_schema
        })
        .to_string();
        serialized.len().div_ceil(4).max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum TokenUsageMetric {
    Estimated {
        tokens: usize,
        estimator: String,
    },
    ProviderReported {
        input_tokens: u64,
        output_tokens: u64,
        total_tokens: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleToolLoadout {
    pub role: Role,
    pub policy_hash: Sha256Digest,
    pub direct_tools: Vec<CatalogToolSchema>,
    pub deferred_tools: Vec<CatalogToolSchema>,
    pub direct_estimated_tokens: usize,
    pub full_baseline_estimated_tokens: usize,
}

impl RoleToolLoadout {
    pub fn discover(&self, query: &str) -> Vec<&CatalogToolSchema> {
        let q = query.to_ascii_lowercase();
        self.deferred_tools
            .iter()
            .filter(|t| {
                t.name.to_ascii_lowercase().contains(&q)
                    || t.description.to_ascii_lowercase().contains(&q)
                    || t.tags
                        .iter()
                        .any(|tag| tag.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn activate(&mut self, tool_name: &str) -> Result<()> {
        if self.direct_tools.iter().any(|t| t.name == tool_name) {
            return Ok(());
        }
        if let Some(pos) = self.deferred_tools.iter().position(|t| t.name == tool_name) {
            let tool = self.deferred_tools.remove(pos);
            self.direct_estimated_tokens += tool.estimated_schema_tokens();
            self.direct_tools.push(tool);
            return Ok(());
        }
        Err(HarnessError::PolicyDenied(format!(
            "tool '{tool_name}' is denied or unknown for role {}",
            self.role
        )))
    }
}

/// Caches optimized loadouts strictly by `(catalog_version, policy_hash)`.
#[derive(Debug, Default)]
pub struct LoadoutCache {
    entries: BTreeMap<(String, String, Role), RoleToolLoadout>,
}

impl LoadoutCache {
    pub fn get_or_build(
        &mut self,
        catalog_version: &str,
        role: Role,
        profile: &RoleProfile,
        catalog: &[CatalogToolSchema],
        target_direct: usize,
    ) -> RoleToolLoadout {
        let policy_hash = compute_policy_hash(profile);
        let key = (
            catalog_version.to_string(),
            policy_hash.as_str().to_string(),
            role,
        );
        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }
        let built = build_role_loadout(role, profile, catalog, target_direct);
        self.entries.insert(key, built.clone());
        built
    }
}

pub fn compute_policy_hash(profile: &RoleProfile) -> Sha256Digest {
    let serialized = serde_json::to_vec(profile).unwrap_or_default();
    Sha256Digest::from_bytes(&serialized)
}

pub fn build_role_loadout(
    role: Role,
    profile: &RoleProfile,
    catalog: &[CatalogToolSchema],
    target_direct: usize,
) -> RoleToolLoadout {
    let target = target_direct.clamp(5, 12);
    let full_baseline_estimated_tokens: usize =
        catalog.iter().map(|t| t.estimated_schema_tokens()).sum();

    let mut eligible: Vec<CatalogToolSchema> = catalog
        .iter()
        .filter(|t| is_eligible(t, role, profile))
        .cloned()
        .collect();

    eligible.sort_by(|a, b| {
        b.is_frequent
            .cmp(&a.is_frequent)
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut direct_tools = Vec::new();
    let mut deferred_tools = Vec::new();
    for tool in eligible {
        if direct_tools.len() < target && (tool.is_frequent || direct_tools.len() < 5) {
            direct_tools.push(tool);
        } else {
            deferred_tools.push(tool);
        }
    }

    let direct_estimated_tokens = direct_tools
        .iter()
        .map(|t| t.estimated_schema_tokens())
        .sum();

    RoleToolLoadout {
        role,
        policy_hash: compute_policy_hash(profile),
        direct_tools,
        deferred_tools,
        direct_estimated_tokens,
        full_baseline_estimated_tokens,
    }
}

fn is_eligible(tool: &CatalogToolSchema, role: Role, profile: &RoleProfile) -> bool {
    if !tool.allowed_roles.contains(&role) {
        return false;
    }
    if profile
        .denied_capabilities
        .contains(&tool.required_capability)
        || !profile
            .allowed_capabilities
            .contains(&tool.required_capability)
    {
        return false;
    }
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadoutComparisonRow {
    pub role: Role,
    pub baseline_tool_count: usize,
    pub direct_tool_count: usize,
    pub deferred_tool_count: usize,
    pub baseline_estimated_tokens: usize,
    pub direct_estimated_tokens: usize,
    pub reduction_percent: f64,
}

pub fn measure_baseline_vs_loadouts(
    catalog: &[CatalogToolSchema],
    profiles: &BTreeMap<Role, RoleProfile>,
    target_direct: usize,
) -> Vec<LoadoutComparisonRow> {
    let mut rows = Vec::new();
    for role in Role::ALL {
        let profile = &profiles[&role];
        let loadout = build_role_loadout(role, profile, catalog, target_direct);
        let base = loadout.full_baseline_estimated_tokens.max(1) as f64;
        let red = ((base - loadout.direct_estimated_tokens as f64) / base) * 100.0;
        rows.push(LoadoutComparisonRow {
            role,
            baseline_tool_count: catalog.len(),
            direct_tool_count: loadout.direct_tools.len(),
            deferred_tool_count: loadout.deferred_tools.len(),
            baseline_estimated_tokens: loadout.full_baseline_estimated_tokens,
            direct_estimated_tokens: loadout.direct_estimated_tokens,
            reduction_percent: red,
        });
    }
    rows
}

type ToolSpecRow<'a> = (
    &'a str,
    &'a str,
    Capability,
    &'a [Role],
    bool,
    &'a [&'a str],
);

/// Deterministic 64-tool approved catalog fixture spanning PM, BE, FE, QA, docs, DB, and GitHub.
pub fn build_large_approved_catalog() -> Vec<CatalogToolSchema> {
    let mut tools = Vec::new();
    let specs: &[ToolSpecRow<'_>] = &[
        // Shared read/docs tools (8)
        (
            "local-workspace",
            "read_file",
            Capability::ReadProjectSource,
            &Role::ALL,
            true,
            &["fs", "read"],
        ),
        (
            "local-workspace",
            "list_dir",
            Capability::ReadProjectSource,
            &Role::ALL,
            true,
            &["fs", "list"],
        ),
        (
            "local-docs",
            "docs_search",
            Capability::ReadProjectSource,
            &Role::ALL,
            true,
            &["docs"],
        ),
        (
            "local-docs",
            "docs_get_section",
            Capability::ReadProjectSource,
            &Role::ALL,
            false,
            &["docs"],
        ),
        (
            "local-workspace",
            "grep_symbol",
            Capability::ReadProjectSource,
            &Role::ALL,
            false,
            &["search"],
        ),
        (
            "local-workspace",
            "git_log_read",
            Capability::ReadProjectSource,
            &Role::ALL,
            false,
            &["git"],
        ),
        (
            "local-workspace",
            "git_diff_read",
            Capability::ReadProjectSource,
            &Role::ALL,
            true,
            &["git"],
        ),
        (
            "local-workspace",
            "contract_inspect",
            Capability::ReadProjectSource,
            &Role::ALL,
            true,
            &["contract"],
        ),
        // PM tools (12)
        (
            "local-pm",
            "intake_preview",
            Capability::ReadPlanningInputs,
            &[Role::ProjectManager],
            true,
            &["pm"],
        ),
        (
            "local-pm",
            "plan_draft",
            Capability::WritePlanningArtifacts,
            &[Role::ProjectManager],
            true,
            &["pm"],
        ),
        (
            "local-pm",
            "ticket_validate",
            Capability::WritePlanningArtifacts,
            &[Role::ProjectManager],
            true,
            &["pm"],
        ),
        (
            "local-pm",
            "ac_matrix_render",
            Capability::WritePlanningArtifacts,
            &[Role::ProjectManager],
            false,
            &["pm"],
        ),
        (
            "local-pm",
            "risk_register_draft",
            Capability::WritePlanningArtifacts,
            &[Role::ProjectManager],
            false,
            &["pm"],
        ),
        (
            "local-pm",
            "openapi_draft",
            Capability::ProposeSharedContract,
            &[Role::ProjectManager],
            false,
            &["pm"],
        ),
        (
            "local-pm",
            "data_model_draft",
            Capability::WritePlanningArtifacts,
            &[Role::ProjectManager],
            false,
            &["pm"],
        ),
        (
            "local-pm",
            "csv_tickets_export",
            Capability::WritePlanningArtifacts,
            &[Role::ProjectManager],
            false,
            &["pm"],
        ),
        (
            "local-github",
            "github_dry_run",
            Capability::ReadPlanningInputs,
            &[Role::ProjectManager],
            true,
            &["github"],
        ),
        (
            "local-github",
            "github_sync",
            Capability::PublishGitHubPlan,
            &[Role::ProjectManager, Role::GodMode],
            false,
            &["github"],
        ),
        (
            "local-github",
            "github_fields_discover",
            Capability::ReadPlanningInputs,
            &[Role::ProjectManager],
            false,
            &["github"],
        ),
        (
            "local-github",
            "github_reconcile_markers",
            Capability::PublishGitHubPlan,
            &[Role::ProjectManager],
            false,
            &["github"],
        ),
        // Backend tools (14)
        (
            "local-workspace",
            "write_file",
            Capability::WriteBackendSource,
            &[Role::BackEnd],
            true,
            &["be", "fs"],
        ),
        (
            "local-workspace",
            "patch_file",
            Capability::WriteBackendSource,
            &[Role::BackEnd],
            true,
            &["be", "fs"],
        ),
        (
            "local-runner",
            "run_profile",
            Capability::RunScopedCommand,
            &[
                Role::BackEnd,
                Role::FrontEnd,
                Role::Testing,
                Role::Security,
                Role::DevOps,
            ],
            true,
            &["test", "cmd"],
        ),
        (
            "local-runner",
            "emit_handoff",
            Capability::UpdateOwnIssueProgress,
            &[
                Role::BackEnd,
                Role::FrontEnd,
                Role::Reviewer,
                Role::Security,
                Role::DevOps,
            ],
            true,
            &["handoff"],
        ),
        (
            "local-db",
            "sandbox_db_migrate",
            Capability::WriteBackendSource,
            &[Role::BackEnd],
            false,
            &["db", "migration"],
        ),
        (
            "local-db",
            "sandbox_db_seed",
            Capability::WriteBackendSource,
            &[Role::BackEnd],
            false,
            &["db"],
        ),
        (
            "local-db",
            "sandbox_db_explain",
            Capability::ReadProjectSource,
            &[Role::BackEnd, Role::Testing],
            false,
            &["db"],
        ),
        (
            "local-db",
            "sandbox_db_rollback_check",
            Capability::WriteBackendSource,
            &[Role::BackEnd],
            false,
            &["db"],
        ),
        (
            "local-be",
            "api_schema_validate",
            Capability::ReadProjectSource,
            &[Role::BackEnd, Role::FrontEnd],
            false,
            &["api"],
        ),
        (
            "local-be",
            "be_lint_check",
            Capability::RunScopedCommand,
            &[Role::BackEnd],
            false,
            &["lint"],
        ),
        (
            "local-be",
            "be_coverage_report",
            Capability::RunScopedCommand,
            &[Role::BackEnd],
            false,
            &["coverage"],
        ),
        (
            "local-be",
            "propose_contract_rev",
            Capability::WriteSharedContract,
            &[Role::BackEnd],
            false,
            &["contract"],
        ),
        (
            "local-be",
            "request_be_pr",
            Capability::RequestPullRequest,
            &[Role::BackEnd],
            false,
            &["pr"],
        ),
        (
            "local-be",
            "be_perf_profile",
            Capability::RunScopedCommand,
            &[Role::BackEnd],
            false,
            &["perf"],
        ),
        // Frontend tools (14)
        (
            "local-fe",
            "fe_write_component",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            true,
            &["fe", "ui"],
        ),
        (
            "local-fe",
            "fe_patch_component",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            true,
            &["fe", "ui"],
        ),
        (
            "local-fe",
            "browser_preview",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd, Role::Testing],
            true,
            &["browser", "ui"],
        ),
        (
            "local-fe",
            "browser_screenshot",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            false,
            &["browser"],
        ),
        (
            "local-fe",
            "a11y_audit",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            false,
            &["a11y"],
        ),
        (
            "local-fe",
            "design_tokens_read",
            Capability::ReadProjectSource,
            &[Role::FrontEnd],
            false,
            &["design"],
        ),
        (
            "local-fe",
            "fe_mock_server_check",
            Capability::RunScopedCommand,
            &[Role::FrontEnd],
            false,
            &["mock"],
        ),
        (
            "local-fe",
            "fe_bundle_analyze",
            Capability::RunScopedCommand,
            &[Role::FrontEnd],
            false,
            &["perf"],
        ),
        (
            "local-fe",
            "fe_typecheck",
            Capability::RunScopedCommand,
            &[Role::FrontEnd],
            false,
            &["ts"],
        ),
        (
            "local-fe",
            "fe_responsive_check",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            false,
            &["ui"],
        ),
        (
            "local-fe",
            "fe_i18n_check",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            false,
            &["i18n"],
        ),
        (
            "local-fe",
            "fe_state_snapshot",
            Capability::WriteFrontendSource,
            &[Role::FrontEnd],
            false,
            &["state"],
        ),
        (
            "local-fe",
            "propose_fe_contract",
            Capability::WriteSharedContract,
            &[Role::FrontEnd],
            false,
            &["contract"],
        ),
        (
            "local-fe",
            "request_fe_pr",
            Capability::RequestPullRequest,
            &[Role::FrontEnd],
            false,
            &["pr"],
        ),
        // Testing tools (10)
        (
            "local-qa",
            "qa_write_test",
            Capability::WriteTestArtifacts,
            &[Role::Testing],
            true,
            &["qa", "test"],
        ),
        (
            "local-qa",
            "report_defect",
            Capability::ReportGitHubDefect,
            &[Role::Testing, Role::Security],
            true,
            &["qa", "defect"],
        ),
        (
            "local-qa",
            "qa_traceability_check",
            Capability::WriteTestArtifacts,
            &[Role::Testing],
            false,
            &["qa"],
        ),
        (
            "local-qa",
            "qa_contract_verify",
            Capability::RunScopedCommand,
            &[Role::Testing],
            false,
            &["qa", "contract"],
        ),
        (
            "local-qa",
            "qa_e2e_headless",
            Capability::RunScopedCommand,
            &[Role::Testing],
            false,
            &["qa", "e2e"],
        ),
        (
            "local-qa",
            "qa_security_probe",
            Capability::RunScopedCommand,
            &[Role::Testing],
            false,
            &["qa", "sec"],
        ),
        (
            "local-qa",
            "qa_a11y_verify",
            Capability::WriteTestArtifacts,
            &[Role::Testing],
            false,
            &["qa", "a11y"],
        ),
        (
            "local-qa",
            "qa_flaky_check",
            Capability::RunScopedCommand,
            &[Role::Testing],
            false,
            &["qa"],
        ),
        (
            "local-qa",
            "qa_fixture_reset",
            Capability::WriteTestArtifacts,
            &[Role::Testing],
            false,
            &["qa"],
        ),
        (
            "local-qa",
            "qa_gate_summary",
            Capability::WriteTestArtifacts,
            &[Role::Testing],
            false,
            &["qa"],
        ),
        // God Mode coordination tools (6) -> total 8+12+14+14+10+6 = 64 tools
        (
            "local-gm",
            "inspect_graph",
            Capability::InspectCatalog,
            &[Role::GodMode],
            true,
            &["gm", "dag"],
        ),
        (
            "local-gm",
            "propose_dispatch",
            Capability::ScheduleDelegation,
            &[Role::GodMode],
            true,
            &["gm", "dag"],
        ),
        (
            "local-gm",
            "request_approval",
            Capability::ScheduleDelegation,
            &[Role::GodMode],
            true,
            &["gm", "approval"],
        ),
        (
            "local-gm",
            "request_repair",
            Capability::ScheduleDelegation,
            &[Role::GodMode],
            true,
            &["gm", "repair"],
        ),
        (
            "local-gm",
            "summarize_run",
            Capability::InspectCatalog,
            &[Role::GodMode],
            false,
            &["gm"],
        ),
        (
            "local-gm",
            "create_draft_pr",
            Capability::CreateDraftPullRequest,
            &[Role::GodMode],
            false,
            &["gm", "pr"],
        ),
    ];

    for (server, name, cap, roles, frequent, tags) in specs {
        let mut allowed_roles = BTreeSet::new();
        for r in *roles {
            allowed_roles.insert(*r);
        }
        tools.push(CatalogToolSchema {
            server_id: (*server).to_string(),
            name: (*name).to_string(),
            description: format!(
                "Execute {name} on {server} with scoped policy validation and bounded output."
            ),
            input_schema: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": {"type": "string", "description": "Scoped target identifier or relative path"},
                    "options": {"type": "object", "description": "Optional execution parameters"},
                    "dry_run": {"type": "boolean", "description": "Preview without applying mutations"}
                }
            }),
            required_capability: *cap,
            allowed_roles,
            is_frequent: *frequent,
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
        });
    }
    tools
}
