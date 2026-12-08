use harness_core::{Capability, HarnessError, Role};
use harness_policy::CustomRoleSpec;

#[test]
fn custom_role_allows_narrowed_subset_after_passing_pre_enable_policy_tests() {
    let raw = r#"
schema_version = 1
name = "backend-api-only"
inherits_from = "back-end"
description = "Narrowed backend role restricted to server/api/** and read-only git checks"
allowed_capabilities = ["read_project_source", "write_backend_source"]
denied_capabilities = ["write_shared_contract"]
allowed_tools = ["read_file", "write_file"]
allowed_write_globs = ["server/api/**"]
allowed_command_profiles = []
can_spawn_specialists = false

[[policy_tests]]
name = "allows-server-api-write"
required_capability = "write_backend_source"
write_path = "server/api/routes.rs"
expected_allow = true

[[policy_tests]]
name = "denies-frontend-write"
required_capability = "write_frontend_source"
write_path = "frontend/App.tsx"
expected_allow = false
"#;

    let spec = CustomRoleSpec::from_toml_str(raw).expect("parse custom role");
    let compiled = spec
        .validate_and_compile()
        .expect("narrowed custom role passes pre-enable tests");
    assert_eq!(compiled.role, Role::BackEnd);
    assert!(
        compiled
            .allowed_capabilities
            .contains(&Capability::WriteBackendSource)
    );
    assert!(
        !compiled
            .allowed_capabilities
            .contains(&Capability::WriteSharedContract)
    );
}

#[test]
fn custom_role_rejects_privilege_escalation_protected_paths_and_missing_negative_test() {
    // 1. Escalating capability from another role fails closed
    let escalated = r#"
schema_version = 1
name = "escalated-be"
inherits_from = "back-end"
description = "Illegal escalation"
allowed_capabilities = ["read_project_source", "publish_git_hub_plan"]
allowed_tools = ["read_file"]
allowed_write_globs = ["server/**"]

[[policy_tests]]
name = "allow-read"
required_capability = "read_project_source"
tool_name = "read_file"
expected_allow = true

[[policy_tests]]
name = "deny-fe"
required_capability = "write_frontend_source"
write_path = "frontend/x.ts"
expected_allow = false
"#;
    let err = CustomRoleSpec::from_toml_str(escalated)
        .unwrap()
        .validate_and_compile()
        .unwrap_err();
    assert!(matches!(err, HarnessError::PolicyDenied(_)));

    // 2. Widening write glob into protected or out-of-scope directory fails closed
    let protected_glob = r#"
schema_version = 1
name = "evil-glob"
inherits_from = "back-end"
description = "Protected glob attempt"
allowed_capabilities = ["read_project_source", "write_backend_source"]
allowed_tools = ["read_file"]
allowed_write_globs = ["config/roles/**"]

[[policy_tests]]
name = "allow-read"
required_capability = "read_project_source"
tool_name = "read_file"
expected_allow = true

[[policy_tests]]
name = "deny-fe"
required_capability = "write_frontend_source"
write_path = "frontend/x.ts"
expected_allow = false
"#;
    let err2 = CustomRoleSpec::from_toml_str(protected_glob)
        .unwrap()
        .validate_and_compile()
        .unwrap_err();
    assert!(matches!(err2, HarnessError::PolicyDenied(_)));

    // 3. Missing negative policy test case fails closed
    let missing_negative = r#"
schema_version = 1
name = "only-positive"
inherits_from = "back-end"
description = "Missing deny test"
allowed_capabilities = ["read_project_source"]
allowed_tools = ["read_file"]
allowed_write_globs = ["server/**"]

[[policy_tests]]
name = "allow-read"
required_capability = "read_project_source"
tool_name = "read_file"
expected_allow = true
"#;
    let err3 = CustomRoleSpec::from_toml_str(missing_negative)
        .unwrap()
        .validate_and_compile()
        .unwrap_err();
    assert!(matches!(err3, HarnessError::PolicyDenied(_)));
}
