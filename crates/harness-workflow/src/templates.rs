use std::collections::{BTreeMap, BTreeSet, VecDeque};

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, CURRENT_SCHEMA_VERSION, HarnessError, PlanId, PlanRevision,
    PlanStatus, Priority, ProjectId, Requirement, RequirementId, Result, Role, SafePathPattern,
    Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation,
    VerificationKind,
};
use harness_policy::DefaultPolicyEngine;
use serde::{Deserialize, Serialize};

use crate::plan::validate_plan_graph;

const FEATURE_TOML: &str = include_str!("../../../config/templates/feature.toml");
const BUGFIX_TOML: &str = include_str!("../../../config/templates/bugfix.toml");
const REFACTOR_TOML: &str = include_str!("../../../config/templates/refactor.toml");

pub const MAX_TEMPLATE_CONCURRENCY: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateStage {
    pub id: String,
    pub title: String,
    pub role: Role,
    pub priority: Priority,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub write_paths: Vec<SafePathPattern>,
    #[serde(default)]
    pub read_paths: Vec<SafePathPattern>,
    #[serde(default)]
    pub deliverables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTemplate {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub description: String,
    pub max_concurrency: u32,
    pub stages: Vec<TemplateStage>,
}

impl WorkflowTemplate {
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let tpl: Self = toml::from_str(raw).map_err(|e| {
            HarnessError::Validation(format!("invalid workflow template TOML: {e}"))
        })?;
        tpl.validate()?;
        Ok(tpl)
    }

    /// Enforces version, concurrency bounds (`1..=2`), acyclic stage DAG, valid roles, and a
    /// mandatory independent `Role::Testing` stage covering prior implementation stages.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return Err(HarnessError::Validation(format!(
                "unsupported template schema_version {}; expected 1",
                self.schema_version
            )));
        }
        if self.id.trim().is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(HarnessError::Validation(format!(
                "invalid template id '{}'",
                self.id
            )));
        }
        if !(1..=MAX_TEMPLATE_CONCURRENCY).contains(&self.max_concurrency) {
            return Err(HarnessError::PolicyDenied(format!(
                "template '{}' max_concurrency={} exceeds policy limit {}",
                self.id, self.max_concurrency, MAX_TEMPLATE_CONCURRENCY
            )));
        }
        if self.stages.is_empty() {
            return Err(HarnessError::Validation(format!(
                "template '{}' must define at least one stage",
                self.id
            )));
        }

        let mut by_id = BTreeMap::new();
        for stage in &self.stages {
            if stage.role == Role::ProjectManager || stage.role == Role::GodMode {
                return Err(HarnessError::PolicyDenied(format!(
                    "template '{}' stage '{}' cannot assign direct execution to {}",
                    self.id, stage.id, stage.role
                )));
            }
            if by_id.insert(stage.id.as_str(), stage).is_some() {
                return Err(HarnessError::Validation(format!(
                    "template '{}' has duplicate stage id '{}'",
                    self.id, stage.id
                )));
            }
        }

        // Kahn's topological sort verifying acyclic stage graph & missing deps
        let mut in_deg: BTreeMap<&str, usize> = BTreeMap::new();
        let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for stage in &self.stages {
            in_deg.entry(stage.id.as_str()).or_insert(0);
            for dep in &stage.depends_on {
                if !by_id.contains_key(dep.as_str()) {
                    return Err(HarnessError::Validation(format!(
                        "template '{}' stage '{}' depends on unknown stage '{}'",
                        self.id, stage.id, dep
                    )));
                }
                *in_deg.entry(stage.id.as_str()).or_insert(0) += 1;
                children
                    .entry(dep.as_str())
                    .or_default()
                    .push(stage.id.as_str());
            }
        }
        let mut q: VecDeque<&str> = in_deg
            .iter()
            .filter_map(|(&id, &deg)| if deg == 0 { Some(id) } else { None })
            .collect();
        let mut visited = 0usize;
        while let Some(u) = q.pop_front() {
            visited += 1;
            if let Some(ch) = children.get(u) {
                for &v in ch {
                    let e = in_deg.get_mut(v).expect("stage exists");
                    *e -= 1;
                    if *e == 0 {
                        q.push_back(v);
                    }
                }
            }
        }
        if visited != self.stages.len() {
            return Err(HarnessError::Validation(format!(
                "template '{}' stage dependency graph contains a cycle",
                self.id
            )));
        }

        // Enforce mandatory independent Testing stage covering non-testing implementation stages.
        let testing_stages: Vec<&TemplateStage> = self
            .stages
            .iter()
            .filter(|s| s.role == Role::Testing)
            .collect();
        if testing_stages.is_empty() {
            return Err(HarnessError::PolicyDenied(format!(
                "template '{}' missing mandatory independent testing stage",
                self.id
            )));
        }

        let mut ancestors_of_testing = BTreeSet::new();
        let mut stack: Vec<&str> = testing_stages
            .iter()
            .flat_map(|s| s.depends_on.iter().map(String::as_str))
            .collect();
        while let Some(cur) = stack.pop() {
            if ancestors_of_testing.insert(cur)
                && let Some(st) = by_id.get(cur)
            {
                for dep in &st.depends_on {
                    stack.push(dep.as_str());
                }
            }
        }

        for stage in &self.stages {
            if matches!(stage.role, Role::BackEnd | Role::FrontEnd | Role::DevOps)
                && !ancestors_of_testing.contains(stage.id.as_str())
            {
                return Err(HarnessError::PolicyDenied(format!(
                    "template '{}' implementation stage '{}' is not covered by an independent testing stage",
                    self.id, stage.id
                )));
            }
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct TemplateRegistry {
    templates: BTreeMap<String, WorkflowTemplate>,
}

impl TemplateRegistry {
    pub fn load_embedded_defaults() -> Result<Self> {
        let mut templates = BTreeMap::new();
        for raw in [FEATURE_TOML, BUGFIX_TOML, REFACTOR_TOML] {
            let tpl = WorkflowTemplate::from_toml_str(raw)?;
            templates.insert(tpl.id.clone(), tpl);
        }
        Ok(Self { templates })
    }

    pub fn list(&self) -> Vec<&WorkflowTemplate> {
        self.templates.values().collect()
    }

    pub fn get(&self, id: &str) -> Result<&WorkflowTemplate> {
        self.templates
            .get(id)
            .ok_or_else(|| HarnessError::NotFound(format!("unknown workflow template '{id}'")))
    }
}

/// Instantiates a validated draft `PlanRevision` from a `WorkflowTemplate`.
pub fn instantiate_plan_from_template(
    template: &WorkflowTemplate,
    project_id: &ProjectId,
    plan_id: &PlanId,
    feature_title: &str,
    policy: &DefaultPolicyEngine,
) -> Result<PlanRevision> {
    template.validate()?;
    if feature_title.trim().is_empty() {
        return Err(HarnessError::Validation(
            "feature_title must not be empty".into(),
        ));
    }

    let req_id = RequirementId::new("REQ-001")?;
    let ac_id = AcceptanceId::new("AC-001")?;

    let mut stage_to_tkt = BTreeMap::new();
    for (idx, st) in template.stages.iter().enumerate() {
        let tid = TicketId::new(format!("TKT-{:03}", idx + 1))?;
        stage_to_tkt.insert(st.id.as_str(), tid);
    }

    let mut tickets = Vec::with_capacity(template.stages.len());
    for st in &template.stages {
        let tid = stage_to_tkt[st.id.as_str()].clone();
        let deps = st
            .depends_on
            .iter()
            .map(|d| stage_to_tkt[d.as_str()].clone())
            .collect();
        tickets.push(Ticket {
            schema_version: CURRENT_SCHEMA_VERSION,
            id: tid,
            plan_id: plan_id.clone(),
            revision: 1,
            title: format!("{}: {}", feature_title.trim(), st.title),
            role: st.role,
            priority: st.priority,
            requirement_ids: vec![req_id.clone()],
            acceptance_ids: vec![ac_id.clone()],
            description: format!("[Template {} / stage {}] {}", template.id, st.id, st.title),
            dependencies: deps,
            scope: TicketScope {
                write_paths: st.write_paths.clone(),
                read_paths: st.read_paths.clone(),
            },
            contract_refs: vec![],
            verification: vec![VerificationExpectation {
                acceptance_id: ac_id.clone(),
                kind: VerificationKind::Integration,
                expected: format!("Verify stage '{}' passes cleanly", st.title),
            }],
            deliverables: st.deliverables.clone(),
            out_of_scope: vec![],
            status: TicketStatus::Draft,
        });
    }

    let raw_digest_input = serde_json::to_vec(&tickets)
        .map_err(|e| HarnessError::Validation(format!("serialize template tickets: {e}")))?;

    let plan = PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: plan_id.clone(),
        project_id: project_id.clone(),
        revision: 1,
        digest: Sha256Digest::from_bytes(&raw_digest_input),
        requirements: vec![Requirement {
            id: req_id.clone(),
            title: feature_title.trim().to_string(),
            motivation: format!("Instantiated from validated '{}' template", template.id),
            priority: Priority::P1,
            actors: vec!["operator".into()],
            preconditions: vec![],
            expected_behavior: template.description.clone(),
            nonfunctional_constraints: vec![format!(
                "max_concurrency <= {}",
                template.max_concurrency
            )],
            acceptance_ids: vec![ac_id.clone()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: ac_id,
            requirement_id: req_id,
            description: "All template stages complete and independent Testing gate passes".into(),
            verification_kind: VerificationKind::Integration,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets,
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };

    validate_plan_graph(&plan, policy)?;
    Ok(plan)
}
