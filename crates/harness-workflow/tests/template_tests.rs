use harness_core::{HarnessError, PlanId, ProjectId};
use harness_policy::DefaultPolicyEngine;
use harness_workflow::{
    TemplateRegistry, WorkflowTemplate, instantiate_plan_from_template, validate_plan_graph,
};

#[test]
fn embedded_workflow_templates_validate_and_instantiate_valid_plans() {
    let reg = TemplateRegistry::load_embedded_defaults().expect("load 3 templates");
    assert_eq!(reg.list().len(), 3);

    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let proj = ProjectId::new("proj-tpl").unwrap();

    for id in ["feature", "bugfix", "refactor"] {
        let tpl = reg.get(id).unwrap();
        let pid = PlanId::new(format!("plan-{id}")).unwrap();
        let plan =
            instantiate_plan_from_template(tpl, &proj, &pid, "Checkout flow", &policy).unwrap();
        let graph = validate_plan_graph(&plan, &policy).unwrap();
        assert_eq!(graph.topological_order.len(), plan.tickets.len());
    }
}

#[test]
fn template_validation_rejects_cycles_missing_testing_and_excess_concurrency() {
    // 1. max_concurrency > 2 rejected
    let high_conc = r#"
schema_version = 1
id = "bad-conc"
name = "Bad"
description = "Too parallel"
max_concurrency = 4

[[stages]]
id = "be"
title = "BE"
role = "back-end"
priority = "P1"
write_paths = ["server/**"]

[[stages]]
id = "qa"
title = "QA"
role = "testing"
priority = "P0"
depends_on = ["be"]
write_paths = ["tests/**"]
"#;
    assert!(matches!(
        WorkflowTemplate::from_toml_str(high_conc),
        Err(HarnessError::PolicyDenied(_))
    ));

    // 2. Missing independent testing stage rejected
    let no_qa = r#"
schema_version = 1
id = "no-qa"
name = "No QA"
description = "Missing testing"
max_concurrency = 2

[[stages]]
id = "be"
title = "BE"
role = "back-end"
priority = "P1"
write_paths = ["server/**"]
"#;
    assert!(matches!(
        WorkflowTemplate::from_toml_str(no_qa),
        Err(HarnessError::PolicyDenied(_))
    ));

    // 3. Cycle rejected
    let cycle = r#"
schema_version = 1
id = "cyclic"
name = "Cyclic"
description = "Cycle"
max_concurrency = 2

[[stages]]
id = "a"
title = "A"
role = "back-end"
priority = "P1"
depends_on = ["b"]
write_paths = ["server/**"]

[[stages]]
id = "b"
title = "B"
role = "testing"
priority = "P0"
depends_on = ["a"]
write_paths = ["tests/**"]
"#;
    assert!(matches!(
        WorkflowTemplate::from_toml_str(cycle),
        Err(HarnessError::Validation(_))
    ));
}
