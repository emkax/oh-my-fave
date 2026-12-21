use std::fs;
use std::path::PathBuf;

use harness_context::{
    ContextLayerEntry, ContextLayerKind, FolderGuideStatus, FolderScanOptions,
    FolderStructureIndex, ManifestBuildRequest, ScaffoldFolderDocsOptions, StructureFindingKind,
    TaskContextManifest, scaffold_missing_folder_guides,
};
use harness_core::{GitSha, ProjectId, Role};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        let p = std::env::temp_dir().join(format!("harness-struct-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn scans_ignores_dirs_detects_missing_empty_oversized_and_broken_links() {
    let tmp = TempDir::new("audit");
    let root = &tmp.0;

    fs::create_dir_all(root.join("server/routes")).unwrap();
    fs::create_dir_all(root.join("web")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::create_dir_all(root.join("node_modules/dep")).unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    fs::create_dir_all(root.join("empty_folder")).unwrap();

    fs::write(
        root.join("README.md"),
        "# Demo\n\nMinimal full-stack demo repository.\n\n- [Server](server/README.md)\n- [Broken](missing/nope.md)\n",
    )
    .unwrap();
    fs::write(
        root.join("server/README.md"),
        "---\ntitle: Server\n---\n# Server\nHTTP API handlers and validation.\n",
    )
    .unwrap();
    fs::write(root.join("server/routes/tasks.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(root.join("web/README.md"), "   \n").unwrap(); // empty guide
    fs::write(root.join("docs/README.md"), "x".repeat(14_000)).unwrap(); // oversized
    fs::write(root.join("node_modules/dep/index.js"), "ignored").unwrap();
    fs::write(root.join("target/debug/bin"), "ignored").unwrap();

    let idx = FolderStructureIndex::scan(root, &FolderScanOptions::default()).unwrap();
    assert!(idx.node("node_modules").is_none());
    assert!(idx.node("target").is_none());
    assert!(idx.node("empty_folder").is_none());

    assert_eq!(
        idx.node("server").unwrap().guide_status,
        FolderGuideStatus::Documented
    );
    assert_eq!(
        idx.node("server").unwrap().summary.as_deref(),
        Some("HTTP API handlers and validation.")
    );
    assert_eq!(idx.node("server").unwrap().owner_role, Some(Role::BackEnd));
    assert_eq!(
        idx.node("server/routes").unwrap().guide_status,
        FolderGuideStatus::MissingGuide
    );
    assert_eq!(
        idx.node("web").unwrap().guide_status,
        FolderGuideStatus::EmptyGuide
    );
    assert!(matches!(
        idx.node("docs").unwrap().guide_status,
        FolderGuideStatus::OversizedGuide { .. }
    ));

    let report = idx.audit(None);
    assert!(!report.passed);
    assert_eq!(report.missing_guide_folders, 1);
    assert_eq!(report.empty_guide_folders, 1);
    assert_eq!(report.oversized_guide_folders, 1);
    assert_eq!(report.broken_link_count, 1);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == StructureFindingKind::BrokenLink && f.folder == ".")
    );
    assert!(
        report.token_reduction_pct > 50.0,
        "compact map should dramatically shrink tokens vs raw baseline: {:?}",
        report
    );

    // Token-budget truncation appends continuation note.
    let tiny = idx.render_compact_map(45, Some(Role::BackEnd));
    assert!(tiny.contains("more folders") || tiny.len() <= 220);
}

#[test]
fn scaffold_respects_dry_run_role_scope_and_never_overwrites() {
    let tmp = TempDir::new("scaffold");
    let root = &tmp.0;

    fs::create_dir_all(root.join("server/handlers")).unwrap();
    fs::create_dir_all(root.join("web/components")).unwrap();
    fs::write(root.join("README.md"), "# Root\nKeep me unchanged.\n").unwrap();
    fs::write(root.join("server/handlers/mod.rs"), "pub mod api;\n").unwrap();
    fs::write(root.join("web/components/App.tsx"), "export {};\n").unwrap();

    // Dry run writes nothing.
    let dry = scaffold_missing_folder_guides(
        root,
        &ScaffoldFolderDocsOptions {
            dry_run: true,
            role_filter: Some(Role::BackEnd),
            max_depth: 4,
        },
    )
    .unwrap();
    assert!(dry.written_files.is_empty());
    assert!(
        dry.planned_files
            .iter()
            .any(|p| p.relative_path == "server/handlers/README.md")
    );
    assert!(
        dry.skipped_out_of_scope
            .iter()
            .any(|f| f == "web" || f == "web/components")
    );
    assert!(!root.join("server/handlers/README.md").exists());

    // Apply as BackEnd writes ONLY server/** and skips web/**.
    let applied = scaffold_missing_folder_guides(
        root,
        &ScaffoldFolderDocsOptions {
            dry_run: false,
            role_filter: Some(Role::BackEnd),
            max_depth: 4,
        },
    )
    .unwrap();
    assert!(
        applied
            .written_files
            .contains(&"server/handlers/README.md".to_string())
    );
    assert!(!root.join("web/components/README.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "# Root\nKeep me unchanged.\n"
    );
}

#[test]
fn manifest_orders_folder_navigation_in_stable_prefix() {
    let manifest = TaskContextManifest::build(ManifestBuildRequest {
        role: Role::BackEnd,
        project_id: ProjectId::new("proj-nav").unwrap(),
        ticket: None,
        base_sha: GitSha::new("abcdef1").unwrap(),
        policy_revision: 1,
        contract_refs: vec![],
        context_window_tokens: 4000,
        reserved_completion_tokens: 500,
        layers: vec![
            ContextLayerEntry::new(ContextLayerKind::WorkingDelta, "Diff", "delta line"),
            ContextLayerEntry::new(
                ContextLayerKind::FolderNavigation,
                "Workspace Map",
                "./ [README.md] — root\nserver/ [README.md] — api\n",
            ),
            ContextLayerEntry::new(ContextLayerKind::WorkspaceInvariant, "Rules", "be safe"),
        ],
    })
    .unwrap();

    assert!(ContextLayerKind::FolderNavigation.is_stable_prefix());
    assert!(!ContextLayerKind::FolderNavigation.is_mandatory_by_default());
    assert_eq!(
        manifest.layers[0].kind,
        ContextLayerKind::WorkspaceInvariant
    );
    assert_eq!(manifest.layers[1].kind, ContextLayerKind::FolderNavigation);
    assert_eq!(manifest.layers[2].kind, ContextLayerKind::WorkingDelta);
}
