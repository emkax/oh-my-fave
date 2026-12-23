//! Live language-server checks. Each test runs only when the server and
//! its dependencies are installed on the host, and prints why it skipped
//! otherwise; the protocol itself is covered offline in `src/lsp.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use harness_agent::AbortSignal;
use harness_agent::lsp::{LspPool, LspSettings, ServerSpec, convert, which};
use harness_agent::tools::diagnostics::DiagnosticsTool;
use harness_agent::tools::{Tool, ToolContext};
use serde_json::json;

fn ws(files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "ohmyfave-lsp-live-{}",
        uuid::Uuid::new_v4().simple()
    ));
    for (p, t) in files {
        let f = root.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, t).unwrap();
    }
    std::fs::canonicalize(root).unwrap()
}

/// A TypeScript with `tsserver.js` that typescript-language-server can use.
fn tsserver_lib() -> Option<PathBuf> {
    let gui = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../gui/node_modules/typescript/lib");
    gui.join("tsserver.js").is_file().then_some(gui)
}

#[tokio::test]
async fn typescript_language_server_reports_type_errors_and_definitions() {
    let (Some(_), Some(lib)) = (which("typescript-language-server"), tsserver_lib()) else {
        eprintln!(
            "skipped: typescript-language-server or a local TypeScript with tsserver.js is not installed"
        );
        return;
    };
    let root = ws(&[
        (
            "tsconfig.json",
            r#"{"compilerOptions":{"strict":true,"noEmit":true,"target":"ES2022","module":"ESNext"}}"#,
        ),
        (
            "src/token.ts",
            "export function verifyToken(t: string): boolean {\n  return t.length > 0;\n}\n",
        ),
        (
            "src/auth.ts",
            "import { verifyToken } from './token';\nexport function check(h: string): number {\n  return verifyToken(h);\n}\n",
        ),
    ]);
    let spec = ServerSpec {
        command: "typescript-language-server".into(),
        args: vec!["--stdio".into()],
        languages: vec!["typescript".into()],
        init_options: Some(json!({"tsserver": {"path": lib.to_string_lossy()}})),
    };
    let pool = LspPool::new(
        &root,
        LspSettings {
            servers: vec![spec],
            start_timeout_secs: 60,
            request_timeout_secs: 60,
            ..Default::default()
        },
        vec![],
    );
    let server = pool.server("typescript").await.expect("server starts");
    let d = server
        .diagnostics(&root.join("src/auth.ts"), Duration::from_millis(1500))
        .await
        .unwrap()
        .expect("diagnostics published");
    let d = convert("src/auth.ts", &d, &server.name);
    assert!(
        d.iter()
            .any(|x| x.line == 3 && x.severity == "error" && x.code.as_deref() == Some("2322")),
        "boolean is not assignable to number: {d:?}"
    );
    let def = server
        .definition(&root.join("src/auth.ts"), 3, 10)
        .await
        .unwrap();
    assert!(
        def.iter().any(|l| l.path == "src/token.ts" && l.line == 1),
        "{def:?}"
    );
    let refs = server
        .references(&root.join("src/token.ts"), 1, 17)
        .await
        .unwrap();
    assert!(refs.iter().any(|l| l.path == "src/auth.ts"), "{refs:?}");
    pool.shutdown().await;

    // Through the tool, with the default server list and init options found
    // from a node_modules next to the project.
    std::os::unix::fs::symlink(
        lib.parent().unwrap().parent().unwrap(),
        root.join("node_modules"),
    )
    .ok();
    let mut ctx = ToolContext::new(&root);
    ctx.lsp = LspPool::new(
        &root,
        LspSettings {
            start_timeout_secs: 60,
            request_timeout_secs: 60,
            ..Default::default()
        },
        vec![],
    );
    let out = DiagnosticsTool
        .execute(
            json!({"paths": ["src/auth.ts"]}),
            &ctx,
            &AbortSignal::new(),
            &|_| {},
        )
        .await;
    let text = out.text_content();
    assert!(out.is_error, "{text}");
    assert!(
        text.contains("src/auth.ts via typescript-language-server"),
        "{text}"
    );
    assert!(text.contains("3:") && text.contains("[2322]"), "{text}");
    ctx.lsp.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn cargo_check_fallback_finds_a_rust_error() {
    if which("cargo").is_none() {
        eprintln!("skipped: cargo not installed");
        return;
    }
    let root = ws(&[
        (
            "Cargo.toml",
            "[package]\nname = \"lsp_live_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        ),
        (
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + c\n}\n",
        ),
    ]);
    let mut ctx = ToolContext::new(&root);
    ctx.lsp = LspPool::new(
        &root,
        LspSettings {
            enabled: false,
            ..Default::default()
        },
        vec![],
    );
    let out = DiagnosticsTool
        .execute(json!({}), &ctx, &AbortSignal::new(), &|_| {})
        .await;
    let text = out.text_content();
    assert!(out.is_error, "{text}");
    assert!(
        text.contains("src/lib.rs:\n  2:9 error [E0425] cannot find value `c`"),
        "{text}"
    );
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .unwrap();
    let out = DiagnosticsTool
        .execute(json!({}), &ctx, &AbortSignal::new(), &|_| {})
        .await;
    assert!(
        !out.is_error && out.text_content().starts_with("PASS"),
        "{}",
        out.text_content()
    );
    let _ = std::fs::remove_dir_all(root);
}
