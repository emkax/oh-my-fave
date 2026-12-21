use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ActionKind, CURRENT_SCHEMA_VERSION, Capability,
    ContractSchema, HarnessError, OpenDecision, PlanId, PlanRevision, PlanStatus, PolicyDecision,
    PolicyEngine, PolicyRequest, Priority, ProjectId, Requirement, RequirementId, Result, Role,
    RunId, SafePathPattern, SessionId, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind, validate_against_schema,
};
use harness_policy::DefaultPolicyEngine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::intake::{IntakeFileDisposition, IntakeInventoryPreview};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmDraftPayload {
    pub plan_id: PlanId,
    pub project_id: ProjectId,
    pub revision: u32,
    pub requirements: Vec<Requirement>,
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    pub user_stories: Vec<String>,
    pub architecture_md: String,
    pub api_contract_yaml: String,
    pub data_model_md: String,
    pub test_plan_md: String,
    pub risks_md: String,
    pub assumptions: Vec<String>,
    pub open_decisions: Vec<OpenDecision>,
    pub exclusions: Vec<String>,
    pub tickets: Vec<Ticket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedManifest {
    pub schema_version: u32,
    pub plan_id: PlanId,
    pub project_id: ProjectId,
    pub revision: u32,
    pub plan_digest: Sha256Digest,
    pub source_inputs: Vec<(String, Sha256Digest)>,
    pub generated_files: BTreeMap<String, Sha256Digest>,
    pub generated_at: String,
}

#[derive(Debug, Clone)]
pub struct RenderedPlanArtifacts {
    pub plan: PlanRevision,
    pub output_dir: PathBuf,
    pub manifest: GeneratedManifest,
}

/// Source of raw JSON PM draft candidates (supports live Pi output or deterministic offline synthesis).
pub trait PmDraftGenerator {
    fn generate_json(&mut self, attempt: u32, previous_error: Option<&str>) -> Result<String>;
}

/// Deterministic offline PM synthesizer turning `IntakeInventoryPreview` into a structured draft.
pub struct DeterministicFixturePmGenerator {
    pub project_id: ProjectId,
    pub plan_id: PlanId,
    pub preview: IntakeInventoryPreview,
}

impl PmDraftGenerator for DeterministicFixturePmGenerator {
    fn generate_json(&mut self, _attempt: u32, _previous_error: Option<&str>) -> Result<String> {
        let req1 = RequirementId::new("REQ-001")?;
        let req2 = RequirementId::new("REQ-002")?;
        let req3 = RequirementId::new("REQ-003")?;
        let ac1 = AcceptanceId::new("AC-001")?;
        let ac2 = AcceptanceId::new("AC-002")?;
        let ac3 = AcceptanceId::new("AC-003")?;

        let tkt1 = TicketId::new("TKT-001")?;
        let tkt2 = TicketId::new("TKT-002")?;
        let tkt3 = TicketId::new("TKT-003")?;

        let source_count = self
            .preview
            .files
            .iter()
            .filter(|f| matches!(f.disposition, IntakeFileDisposition::Accepted { .. }))
            .count();

        let payload = PmDraftPayload {
            plan_id: self.plan_id.clone(),
            project_id: self.project_id.clone(),
            revision: 1,
            requirements: vec![
                Requirement {
                    id: req1.clone(),
                    title: "Validated task creation backend endpoint".into(),
                    motivation: "Persist valid tasks reliably and reject blank titles.".into(),
                    priority: Priority::P1,
                    actors: vec!["Local Operator".into()],
                    preconditions: vec!["TaskStore initialized".into()],
                    expected_behavior: "POST /tasks returns 201 on valid title and 400 on blank input.".into(),
                    nonfunctional_constraints: vec!["Offline deterministic Node runtime".into()],
                    acceptance_ids: vec![ac1.clone()],
                },
                Requirement {
                    id: req2.clone(),
                    title: "Accessible frontend task view states".into(),
                    motivation: "Provide clear loading, empty, error, and success UI feedback.".into(),
                    priority: Priority::P1,
                    actors: vec!["Local Operator".into()],
                    preconditions: vec!["API contract approved".into()],
                    expected_behavior: "TaskViewModel renders semantic ARIA regions for all states.".into(),
                    nonfunctional_constraints: vec!["Semantic ARIA role=status/alert/list".into()],
                    acceptance_ids: vec![ac2.clone()],
                },
                Requirement {
                    id: req3.clone(),
                    title: "Independent integrated end-to-end verification".into(),
                    motivation: "Verify backend, frontend, and contract integration on exact SHA.".into(),
                    priority: Priority::P0,
                    actors: vec!["Testing Role".into()],
                    preconditions: vec!["TKT-001 and TKT-002 integrated".into()],
                    expected_behavior: "Automated E2E test verifies task creation and listing.".into(),
                    nonfunctional_constraints: vec!["Zero external service calls".into()],
                    acceptance_ids: vec![ac3.clone()],
                },
            ],
            acceptance_criteria: vec![
                AcceptanceCriterion {
                    id: ac1.clone(),
                    requirement_id: req1.clone(),
                    description: "Given a valid title, POST /tasks returns 201; blank returns 400.".into(),
                    verification_kind: VerificationKind::Unit,
                },
                AcceptanceCriterion {
                    id: ac2.clone(),
                    requirement_id: req2.clone(),
                    description: "TaskViewModel renders empty, error, and success ARIA summaries.".into(),
                    verification_kind: VerificationKind::Unit,
                },
                AcceptanceCriterion {
                    id: ac3.clone(),
                    requirement_id: req3.clone(),
                    description: "Integrated E2E suite passes against exact integrated commit SHA.".into(),
                    verification_kind: VerificationKind::E2e,
                },
            ],
            user_stories: vec![
                "As a Local Operator, I can create a task with a validated title so it is listed immediately.".into(),
                "As a Local Operator, I see accessible error and loading states when submitting tasks.".into(),
            ],
            architecture_md: format!(
                "# Architecture\n\nSynthesized from {source_count} vetted intake files.\n- Backend: `server/`\n- Frontend: `web/`\n- Contract: `contracts/api-contract.yaml`\n- Tests: `tests/`\n"
            ),
            api_contract_yaml: "openapi: 3.0.3\ninfo:\n  title: Demo Task Tracker\n  version: 1.0.0\npaths:\n  /tasks:\n    get:\n      responses:\n        '200':\n          description: OK\n    post:\n      responses:\n        '201':\n          description: Created\n".into(),
            data_model_md: "# Data Model\n\n- `Task`: `{ id: number, title: string, completed: boolean }`\n".into(),
            test_plan_md: "# Test Plan\n\n- `AC-001` -> `server/server.test.mjs`\n- `AC-002` -> `web/app.test.mjs`\n- `AC-003` -> `tests/e2e.test.mjs`\n".into(),
            risks_md: "# Risks\n\n- Contract drift between `server/` and `web/`.\n- Untrusted input documents treated strictly as data.\n".into(),
            assumptions: vec![
                "Single local operator using in-memory fixture store for MVP.".into(),
                "Untrusted reference examples cannot grant execution capabilities.".into(),
            ],
            open_decisions: vec![],
            exclusions: vec!["Multi-user authentication deferred".into()],
            tickets: vec![
                Ticket {
                    schema_version: CURRENT_SCHEMA_VERSION,
                    id: tkt1.clone(),
                    plan_id: self.plan_id.clone(),
                    revision: 1,
                    title: "Implement validated task store endpoints".into(),
                    role: Role::BackEnd,
                    priority: Priority::P1,
                    requirement_ids: vec![req1],
                    acceptance_ids: vec![ac1.clone()],
                    description: "Implement POST/GET /tasks validation in server/.".into(),
                    dependencies: vec![],
                    scope: TicketScope {
                        write_paths: vec![SafePathPattern::new("server/**")?],
                        read_paths: vec![SafePathPattern::new("contracts/**")?],
                    },
                    contract_refs: vec!["contracts/api-contract.yaml#/paths/~1tasks".into()],
                    verification: vec![VerificationExpectation {
                        acceptance_id: ac1,
                        kind: VerificationKind::Unit,
                        expected: "node --test server/server.test.mjs exits 0".into(),
                    }],
                    deliverables: vec!["implementation".into(), "tests".into(), "handoff".into()],
                    out_of_scope: vec!["Frontend UI edits".into()],
                    status: TicketStatus::Draft,
                },
                Ticket {
                    schema_version: CURRENT_SCHEMA_VERSION,
                    id: tkt2.clone(),
                    plan_id: self.plan_id.clone(),
                    revision: 1,
                    title: "Implement accessible task list UI state".into(),
                    role: Role::FrontEnd,
                    priority: Priority::P1,
                    requirement_ids: vec![req2],
                    acceptance_ids: vec![ac2.clone()],
                    description: "Implement TaskViewModel loading/empty/error/success states in web/.".into(),
                    dependencies: vec![],
                    scope: TicketScope {
                        write_paths: vec![SafePathPattern::new("web/**")?],
                        read_paths: vec![SafePathPattern::new("contracts/**")?],
                    },
                    contract_refs: vec!["contracts/api-contract.yaml#/paths/~1tasks".into()],
                    verification: vec![VerificationExpectation {
                        acceptance_id: ac2,
                        kind: VerificationKind::Unit,
                        expected: "node --test web/app.test.mjs exits 0".into(),
                    }],
                    deliverables: vec!["ui".into(), "tests".into(), "handoff".into()],
                    out_of_scope: vec!["Backend edits".into()],
                    status: TicketStatus::Draft,
                },
                Ticket {
                    schema_version: CURRENT_SCHEMA_VERSION,
                    id: tkt3,
                    plan_id: self.plan_id.clone(),
                    revision: 1,
                    title: "Verify integrated end-to-end task flow".into(),
                    role: Role::Testing,
                    priority: Priority::P0,
                    requirement_ids: vec![req3],
                    acceptance_ids: vec![ac3.clone()],
                    description: "Run independent E2E verification on integrated SHA.".into(),
                    dependencies: vec![tkt1, tkt2],
                    scope: TicketScope {
                        write_paths: vec![SafePathPattern::new("tests/**")?],
                        read_paths: vec![
                            SafePathPattern::new("contracts/**")?,
                            SafePathPattern::new("server/**")?,
                            SafePathPattern::new("web/**")?,
                        ],
                    },
                    contract_refs: vec!["contracts/api-contract.yaml#/paths/~1tasks".into()],
                    verification: vec![VerificationExpectation {
                        acceptance_id: ac3,
                        kind: VerificationKind::E2e,
                        expected: "node --test tests/e2e.test.mjs exits 0".into(),
                    }],
                    deliverables: vec!["test-plan".into(), "gate-evidence".into()],
                    out_of_scope: vec!["Application code edits".into()],
                    status: TicketStatus::Draft,
                },
            ],
        };

        serde_json::to_string_pretty(&payload)
            .map_err(|e| HarnessError::Validation(format!("serialize PM draft: {e}")))
    }
}

/// Runs bounded schema validation + repair attempts (default max 2 corrective attempts).
pub fn generate_validated_pm_payload(
    generator: &mut dyn PmDraftGenerator,
    max_repair_rounds: u32,
) -> Result<PmDraftPayload> {
    let mut last_err: Option<String> = None;
    for attempt in 0..=max_repair_rounds {
        let raw = generator.generate_json(attempt, last_err.as_deref())?;
        match parse_and_validate_pm_payload(&raw) {
            Ok(payload) => return Ok(payload),
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }
    }
    Err(HarnessError::Validation(format!(
        "PM draft failed schema validation after {} repair rounds: {}",
        max_repair_rounds,
        last_err.unwrap_or_default()
    )))
}

pub fn parse_and_validate_pm_payload(raw: &str) -> Result<PmDraftPayload> {
    let payload: PmDraftPayload = serde_json::from_str(raw)
        .map_err(|e| HarnessError::Validation(format!("PM JSON parse failed: {e}")))?;

    if payload.requirements.is_empty()
        || payload.acceptance_criteria.is_empty()
        || payload.tickets.is_empty()
    {
        return Err(HarnessError::Validation(
            "PM payload must include non-empty requirements, acceptance_criteria, and tickets"
                .into(),
        ));
    }

    let mut req_ids = BTreeSet::new();
    for r in &payload.requirements {
        if !req_ids.insert(r.id.clone()) {
            return Err(HarnessError::Validation(format!(
                "duplicate requirement ID {}",
                r.id
            )));
        }
    }
    let mut ac_ids = BTreeSet::new();
    for ac in &payload.acceptance_criteria {
        if !ac_ids.insert(ac.id.clone()) {
            return Err(HarnessError::Validation(format!(
                "duplicate acceptance ID {}",
                ac.id
            )));
        }
        if !req_ids.contains(&ac.requirement_id) {
            return Err(HarnessError::Validation(format!(
                "acceptance {} references unknown requirement {}",
                ac.id, ac.requirement_id
            )));
        }
    }

    let mut tkt_ids = BTreeSet::new();
    for t in &payload.tickets {
        t.validate()?;
        if !tkt_ids.insert(t.id.clone()) {
            return Err(HarnessError::Validation(format!(
                "duplicate ticket ID {}",
                t.id
            )));
        }
        let val: Value = serde_json::to_value(t)
            .map_err(|e| HarnessError::Validation(format!("serialize ticket: {e}")))?;
        validate_against_schema(ContractSchema::TicketV1, &val)?;
    }

    // Check every AC is covered by at least one ticket.
    let covered_acs: BTreeSet<AcceptanceId> = payload
        .tickets
        .iter()
        .flat_map(|t| t.acceptance_ids.iter().cloned())
        .collect();
    for ac in &ac_ids {
        if !covered_acs.contains(ac) {
            return Err(HarnessError::Validation(format!(
                "acceptance criterion {ac} is not covered by any ticket"
            )));
        }
    }

    Ok(payload)
}

/// Renders all 12 PM artifacts into `to-create/generated/<plan-id>/`, enforcing PM policy boundaries.
pub fn render_pm_artifacts(
    project_root: &Path,
    policy: &DefaultPolicyEngine,
    preview: &IntakeInventoryPreview,
    payload: &PmDraftPayload,
    run_id: &RunId,
    session_id: &SessionId,
) -> Result<RenderedPlanArtifacts> {
    let out_rel_dir = format!("to-create/generated/{}", payload.plan_id);
    let out_dir = project_root.join(&out_rel_dir);

    let files_to_write = build_rendered_file_map(payload)?;

    // Policy check on EVERY output path as project-manager role (fails closed if any path leaves to-create/generated).
    for filename in files_to_write.keys() {
        let rel_file = format!("{out_rel_dir}/{filename}");
        let safe = SafePathPattern::new(&rel_file)?;
        let req = PolicyRequest {
            project_id: payload.project_id.clone(),
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            role: Role::ProjectManager,
            ticket_id: None,
            policy_revision: 1,
            required_capability: Capability::WritePlanningArtifacts,
            action: ActionKind::WritePath { path: safe },
            arg_digest: Sha256Digest::from_bytes(rel_file.as_bytes()),
            approval_id: None,
        };
        if !matches!(policy.evaluate(&req, None)?, PolicyDecision::Allow { .. }) {
            return Err(HarnessError::PolicyDenied(format!(
                "PM policy denied write to {rel_file}"
            )));
        }
    }

    fs::create_dir_all(&out_dir)
        .map_err(|e| HarnessError::Io(format!("create {}: {e}", out_dir.display())))?;

    let mut generated_hashes = BTreeMap::new();
    for (filename, content) in &files_to_write {
        let abs = out_dir.join(filename);
        fs::write(&abs, content.as_bytes())
            .map_err(|e| HarnessError::Io(format!("write {}: {e}", abs.display())))?;
        generated_hashes.insert(
            filename.clone(),
            Sha256Digest::from_bytes(content.as_bytes()),
        );
    }

    let plan_digest = compute_plan_digest(payload);
    let source_inputs: Vec<(String, Sha256Digest)> = preview
        .files
        .iter()
        .filter_map(|f| {
            f.sha256
                .as_ref()
                .map(|h| (f.relative_path.clone(), h.clone()))
        })
        .collect();

    let manifest = GeneratedManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: payload.plan_id.clone(),
        project_id: payload.project_id.clone(),
        revision: payload.revision,
        plan_digest: plan_digest.clone(),
        source_inputs,
        generated_files: generated_hashes,
        generated_at: Utc::now().to_rfc3339(),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| HarnessError::Validation(format!("serialize manifest: {e}")))?;
    fs::write(out_dir.join("manifest.json"), manifest_json.as_bytes())
        .map_err(|e| HarnessError::Io(format!("write manifest.json: {e}")))?;

    let plan = PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: payload.plan_id.clone(),
        project_id: payload.project_id.clone(),
        revision: payload.revision,
        digest: plan_digest,
        requirements: payload.requirements.clone(),
        acceptance_criteria: payload.acceptance_criteria.clone(),
        assumptions: payload.assumptions.clone(),
        open_decisions: payload.open_decisions.clone(),
        exclusions: payload.exclusions.clone(),
        tickets: payload.tickets.clone(),
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };
    let plan_val = serde_json::to_value(&plan)
        .map_err(|e| HarnessError::Validation(format!("serialize plan: {e}")))?;
    validate_against_schema(ContractSchema::PlanRevisionV1, &plan_val)?;

    Ok(RenderedPlanArtifacts {
        plan,
        output_dir: out_dir,
        manifest,
    })
}

fn compute_plan_digest(payload: &PmDraftPayload) -> Sha256Digest {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    Sha256Digest::from_bytes(&bytes)
}

fn build_rendered_file_map(p: &PmDraftPayload) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();

    let mut req_md = String::from("# Requirements\n\n");
    for r in &p.requirements {
        req_md.push_str(&format!(
            "## {} — {} ({:?})\n- Motivation: {}\n- Actors: {}\n- Behavior: {}\n- Acceptance IDs: {}\n\n",
            r.id,
            r.title,
            r.priority,
            r.motivation,
            r.actors.join(", "),
            r.expected_behavior,
            r.acceptance_ids.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(", ")
        ));
    }
    req_md.push_str("## Assumptions\n");
    for a in &p.assumptions {
        req_md.push_str(&format!("- {a}\n"));
    }
    req_md.push_str("\n## Exclusions\n");
    for e in &p.exclusions {
        req_md.push_str(&format!("- {e}\n"));
    }
    map.insert("REQUIREMENTS.MD".into(), req_md);

    let mut stories_md = String::from("# User Stories\n\n");
    for s in &p.user_stories {
        stories_md.push_str(&format!("- {s}\n"));
    }
    map.insert("USER-STORIES.MD".into(), stories_md);

    let mut ac_md = String::from("# Acceptance Criteria\n\n");
    for ac in &p.acceptance_criteria {
        ac_md.push_str(&format!(
            "- **{}** ({}, `{:?}`): {}\n",
            ac.id, ac.requirement_id, ac.verification_kind, ac.description
        ));
    }
    map.insert("ACCEPTANCE-CRITERIA.MD".into(), ac_md);

    map.insert("ARCHITECTURE.MD".into(), p.architecture_md.clone());
    map.insert("API-CONTRACT.yaml".into(), p.api_contract_yaml.clone());
    map.insert("DATA-MODEL.md".into(), p.data_model_md.clone());
    map.insert("TEST-PLAN.MD".into(), p.test_plan_md.clone());
    map.insert("RISKS.MD".into(), p.risks_md.clone());

    let tickets_json = serde_json::to_string_pretty(&p.tickets)
        .map_err(|e| HarnessError::Validation(format!("serialize tickets.json: {e}")))?;
    map.insert("tickets.json".into(), tickets_json);

    let mut csv =
        String::from("id,title,role,priority,requirements,acceptance,dependencies,write_paths\n");
    let mut trace = String::from("requirement_id,acceptance_id,ticket_id,role,verification_kind\n");
    for t in &p.tickets {
        let reqs = t
            .requirement_ids
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let acs = t
            .acceptance_ids
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let deps = t
            .dependencies
            .iter()
            .map(|d| d.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let wpaths = t
            .scope
            .write_paths
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(";");
        csv.push_str(&format!(
            "{},{},{},{:?},{},{},{},{}\n",
            t.id,
            t.title.replace(',', " "),
            t.role,
            t.priority,
            reqs,
            acs,
            deps,
            wpaths
        ));

        for v in &t.verification {
            for r in &t.requirement_ids {
                trace.push_str(&format!(
                    "{},{},{},{},{:?}\n",
                    r, v.acceptance_id, t.id, t.role, v.kind
                ));
            }
        }
    }
    map.insert("tickets.csv".into(), csv);
    map.insert("TRACEABILITY.csv".into(), trace);

    // Concise agent navigation hub for this generated plan revision.
    let plan_readme = format!(
        "# Plan `{}` (rev {})\n\n\
Generated PM planning package: {} requirement(s), {} acceptance criteria, {} ticket(s).\n\n\
## Reading Order\n\n\
1. [`REQUIREMENTS.MD`](REQUIREMENTS.MD) — Scope, actors, assumptions, exclusions\n\
2. [`ACCEPTANCE-CRITERIA.MD`](ACCEPTANCE-CRITERIA.MD) — Verifiable AC definitions\n\
3. [`ARCHITECTURE.MD`](ARCHITECTURE.MD) & [`FOLDER-STRUCTURE.md`](FOLDER-STRUCTURE.md) — Target directories & role ownership\n\
4. [`API-CONTRACT.yaml`](API-CONTRACT.yaml) & [`DATA-MODEL.md`](DATA-MODEL.md) — Shared contracts\n\
5. [`tickets.json`](tickets.json) / [`tickets.csv`](tickets.csv) & [`TRACEABILITY.csv`](TRACEABILITY.csv) — Executable ticket DAG\n\
6. [`TEST-PLAN.MD`](TEST-PLAN.MD) & [`RISKS.MD`](RISKS.MD) — Verification strategy and risks\n\
7. [`manifest.json`](manifest.json) — SHA-256 provenance manifest\n",
        p.plan_id,
        p.revision,
        p.requirements.len(),
        p.acceptance_criteria.len(),
        p.tickets.len(),
    );
    map.insert("README.md".into(), plan_readme);

    // Target project folder blueprint derived from ticket write scopes and roles.
    let mut folder_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for t in &p.tickets {
        for wp in &t.scope.write_paths {
            let root_dir = wp
                .as_str()
                .split('/')
                .next()
                .unwrap_or("")
                .trim_end_matches('*');
            if !root_dir.is_empty() {
                folder_owners
                    .entry(root_dir.to_string())
                    .or_default()
                    .insert(t.role.as_str().to_string());
            }
        }
    }
    let mut folder_md = String::from(
        "# Target Folder Structure\n\n\
Every non-empty source folder must contain a concise `.md` guide (keep existing `.md`, else add `README.md`).\n\n\
| Folder | Owning Role(s) | Required Guide |\n\
|---|---|---|\n",
    );
    for (dir, owners) in &folder_owners {
        let joined = owners.iter().cloned().collect::<Vec<_>>().join(", ");
        folder_md.push_str(&format!("| `{dir}/` | `{joined}` | `{dir}/README.md` |\n"));
    }
    folder_md.push_str(
        "\nRun `ohmyfave structure audit --strict` to verify documentation coverage and link health.\n",
    );
    map.insert("FOLDER-STRUCTURE.md".into(), folder_md);

    Ok(map)
}
