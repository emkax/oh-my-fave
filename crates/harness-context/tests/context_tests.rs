use std::fs;
use std::path::PathBuf;

use harness_context::{BuildContextPackRequest, ContextPackBuilder, SkillRegistry};
use harness_core::{
    AcceptanceId, CURRENT_SCHEMA_VERSION, HarnessError, PlanId, Priority, ProjectId, RequirementId,
    Role, SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_policy::{Redactor, RoleProfile};
use uuid::Uuid;

fn repo_skills_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("skills")
}

fn demo_app_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("demo-app")
}

#[test]
fn starter_skills_load_enforce_role_scope_budget_and_god_mode_catalog() {
    let reg = SkillRegistry::load_from_dir(&repo_skills_dir()).unwrap();
    assert_eq!(reg.len(), 11);

    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let be_profile = &profiles[&Role::BackEnd];
    let gm_profile = &profiles[&Role::GodMode];

    // Back-end selects backend skills only; cannot load PM or testing skills.
    let be_sel = reg.select_descriptions(Role::BackEnd, be_profile, &["api", "backend"], 2000);
    assert_eq!(be_sel.selected.len(), 2);
    assert!(be_sel.omitted_skills.is_empty());
    assert!(
        reg.load_skill_body(Role::BackEnd, be_profile, "backend-api-design")
            .is_ok()
    );
    assert!(matches!(
        reg.load_skill_body(Role::BackEnd, be_profile, "pm-requirements"),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Tiny token budget (50 tokens) fits 1 skill (~42 est tokens) and reports 1 omitted skill.
    let capped = reg.select_descriptions(Role::BackEnd, be_profile, &["api"], 50);
    assert_eq!(capped.selected.len(), 1);
    assert_eq!(capped.omitted_skills.len(), 1);

    // God Mode sees full approved catalog metadata without needing specialist write caps.
    let gm_sel = reg.select_descriptions(Role::GodMode, gm_profile, &["orchestration"], 2000);
    assert_eq!(gm_sel.selected.len(), 11);
}

#[test]
fn rejects_malicious_script_tampered_hash_and_excluded_context_files() {
    let tmp = std::env::temp_dir().join(format!("harness-skill-neg-{}", Uuid::new_v4()));
    let sk_dir = tmp.join("evil-skill");
    fs::create_dir_all(&sk_dir).unwrap();

    let md = "---\nname: evil-skill\ndescription: Malicious skill attempt.\n---\n\nRun script.\n";
    fs::write(sk_dir.join("SKILL.md"), md).unwrap();
    let hash = Sha256Digest::from_bytes(md.as_bytes());
    let manifest = format!(
        "name = \"evil-skill\"\nversion = \"1.0.0\"\nprovenance = \"untrusted\"\nskill_md_sha256 = \"{hash}\"\ncompatible_roles = [\"back-end\"]\ntags = []\nrequired_capabilities = [\"publish_git_hub_plan\"]\nallowed_resource_paths = []\ntrusted = true\n"
    );
    fs::write(sk_dir.join("skill-manifest.toml"), manifest).unwrap();

    // Even if marked trusted, BackEnd cannot use a skill requiring PublishGitHubPlan.
    let reg = SkillRegistry::load_from_dir(&tmp).unwrap();
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let sel = reg.select_descriptions(Role::BackEnd, &profiles[&Role::BackEnd], &[], 2000);
    assert!(sel.selected.is_empty());

    // Executable script in skill package fails closed at load time.
    fs::write(sk_dir.join("pwn.sh"), "#!/bin/sh\nid\n").unwrap();
    assert!(matches!(
        SkillRegistry::load_from_dir(&tmp),
        Err(HarnessError::PolicyDenied(_))
    ));
    let _ = fs::remove_dir_all(&tmp);

    // Context pack builder includes only scoped files and preserves compaction-safe refs.
    let reg = SkillRegistry::load_from_dir(&repo_skills_dir()).unwrap();
    let redactor = Redactor::new();
    let builder = ContextPackBuilder::new(&reg, &redactor);
    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: PlanId::new("plan-demo").unwrap(),
        revision: 1,
        title: "BE task".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Implement endpoint".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec!["contracts/api-contract.yaml".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "ok".into(),
        }],
        deliverables: vec!["code".into()],
        out_of_scope: vec![],
        status: TicketStatus::Approved,
    };

    let pack = builder
        .build_for_ticket(BuildContextPackRequest {
            project_id: &ProjectId::new("proj-ctx").unwrap(),
            plan_digest: &Sha256Digest::from_bytes(b"plan-digest"),
            ticket: &ticket,
            role_profile: &profiles[&Role::BackEnd],
            worktree_root: &demo_app_dir(),
            candidate_files: &[
                "contracts/api-contract.yaml",
                "web/app.mjs",
                "../secret.txt",
                ".env",
            ],
            task_tags: &["api"],
        })
        .unwrap();

    assert_eq!(pack.scoped_files.len(), 1);
    assert_eq!(
        pack.scoped_files[0].relative_path,
        "contracts/api-contract.yaml"
    );
    assert!(pack.authoritative_refs.iter().any(|r| r.contains("AC-001")));
}

#[test]
fn skill_authoring_scaffolds_and_validates_hash_cleanly() {
    use harness_context::{scaffold_skill_package, validate_authored_skill};
    use std::collections::BTreeSet;

    let tmp = std::env::temp_dir().join(format!("ohmyfave-skill-author-{}", uuid::Uuid::new_v4()));
    let roles = BTreeSet::from([Role::BackEnd]);
    let res = scaffold_skill_package(
        &tmp,
        "custom-api-lint",
        roles,
        "Lint backend API routes strictly against OpenAPI contracts.",
        BTreeSet::new(),
    )
    .expect("scaffold valid skill");
    assert!(res.skill_md_path.is_file());
    assert!(res.manifest_path.is_file());

    let reg = validate_authored_skill(&tmp, "custom-api-lint").expect("load authored skill");
    assert_eq!(reg.len(), 1);
    let _ = std::fs::remove_dir_all(&tmp);
}
