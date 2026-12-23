//! File-localization benchmark: for fixed tasks with known relevant files,
//! compares `repo::locate` with a keyword-count baseline (rank files by how
//! often the task's words occur in them, roughly what grepping each word
//! gives an agent). Measures recall of the relevant source files and tests,
//! the rank of the first relevant file, and tokens to read.
//!
//! Set `OHMYFAVE_WRITE_BENCH=1` to write the results to
//! `benchmarks/native-agent/localization.json`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use harness_agent::repo::RepoIndex;
use harness_agent::repo::locate::{Options, locate};
use serde_json::{Value, json};

struct Case {
    repo: &'static str,
    task: &'static str,
    gold: &'static [&'static str],
    gold_tests: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        repo: "authapp",
        task: "Users get logged out after refreshing their session: the refresh token is rejected even though it has not expired",
        gold: &[
            "src/services/token.service.ts",
            "src/controllers/auth.controller.ts",
            "src/models/session.model.ts",
        ],
        gold_tests: &["tests/token.service.test.ts", "tests/auth.test.ts"],
    },
    Case {
        repo: "authapp",
        task: "perbaiki bug autentikasi: login gagal walaupun kata sandi pengguna benar",
        gold: &[
            "src/controllers/auth.controller.ts",
            "src/services/password.service.ts",
            "src/models/user.model.ts",
        ],
        gold_tests: &["tests/auth.test.ts"],
    },
    Case {
        repo: "authapp",
        task: "Requests with a lowercase 'bearer' prefix get 401 from the auth middleware",
        gold: &[
            "src/middleware/authenticate.ts",
            "src/services/token.service.ts",
        ],
        gold_tests: &[],
    },
    Case {
        repo: "authapp",
        task: "Refund amounts are off by one cent for some values",
        gold: &[
            "src/services/payment.service.ts",
            "src/routes/payment.routes.ts",
        ],
        gold_tests: &["tests/payment.test.ts"],
    },
    Case {
        repo: "authapp",
        task: "Emails are sent from the wrong sender address",
        gold: &["src/services/email.service.ts", "src/config.ts"],
        gold_tests: &["tests/email.test.ts"],
    },
    Case {
        repo: "shop",
        task: "Order total ignores the coupon discount",
        gold: &[
            "app/services/pricing.py",
            "app/services/coupons.py",
            "app/models/order.py",
        ],
        gold_tests: &["tests/test_pricing.py"],
    },
    Case {
        repo: "shop",
        task: "pesanan: diskon kupon tidak diterapkan pada total harga",
        gold: &[
            "app/services/pricing.py",
            "app/services/coupons.py",
            "app/models/order.py",
        ],
        gold_tests: &["tests/test_pricing.py"],
    },
    Case {
        repo: "shop",
        task: "An invalid JWT on GET /users/me should return 401 instead of crashing",
        gold: &["app/auth/deps.py", "app/auth/jwt.py", "app/api/users.py"],
        gold_tests: &["tests/test_auth.py"],
    },
    Case {
        repo: "self",
        task: "web_fetch follows a redirect to a private IP address",
        gold: &["crates/harness-agent/src/tools/web.rs"],
        gold_tests: &[],
    },
    Case {
        repo: "self",
        task: "apply_patch leaves files half-changed when a later write fails",
        gold: &["crates/harness-agent/src/tools/patch.rs"],
        gold_tests: &[],
    },
    Case {
        repo: "self",
        task: "A subagent can run in yolo mode when its parent is in ask mode",
        gold: &[
            "crates/harness-agent/src/subagent.rs",
            "crates/harness-agent/src/tools/task.rs",
        ],
        gold_tests: &["crates/harness-agent/tests/subagents.rs"],
    },
    Case {
        repo: "self",
        task: "The permission gate lets a write through a symlink escape the workspace",
        gold: &["crates/harness-agent/src/permission.rs"],
        gold_tests: &[],
    },
    Case {
        repo: "self",
        task: "A background job keeps running after the session ends",
        gold: &["crates/harness-agent/src/tools/jobs.rs"],
        gold_tests: &[],
    },
];

fn root_of(repo: &str) -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    match repo {
        "self" => manifest.join("../.."),
        r => manifest.join("tests/fixtures/localize").join(r),
    }
    .canonicalize()
    .unwrap()
}

/// Keyword-count baseline: files ranked by occurrences of the task's words.
fn baseline(idx: &RepoIndex, task: &str) -> Vec<String> {
    const SKIP: &[&str] = &[
        "the", "and", "for", "from", "with", "that", "this", "when", "after", "even", "though",
        "has", "not", "get", "are", "its", "some", "off", "one", "should", "instead", "can", "run",
        "yang", "pada", "tidak", "walaupun",
    ];
    let words: Vec<String> = task
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.len() >= 3 && !SKIP.contains(w))
        .map(String::from)
        .collect();
    let mut scored: Vec<(usize, String)> = Vec::new();
    for (i, f) in idx.files.iter().enumerate() {
        if !f.lang.is_code() {
            continue;
        }
        let Some(text) = idx.read_text(i) else {
            continue;
        };
        let lower = text.to_lowercase() + " " + &f.rel.to_lowercase();
        let n: usize = words
            .iter()
            .map(|w| lower.matches(w.as_str()).count())
            .sum();
        if n > 0 {
            scored.push((n, f.rel.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, p)| p).collect()
}

fn recall(found: &[String], gold: &[&str], k: usize) -> f64 {
    if gold.is_empty() {
        return 1.0;
    }
    let top: HashSet<&str> = found.iter().take(k).map(String::as_str).collect();
    gold.iter().filter(|g| top.contains(*g)).count() as f64 / gold.len() as f64
}

fn reciprocal_rank(found: &[String], gold: &[&str]) -> f64 {
    found
        .iter()
        .position(|f| gold.contains(&f.as_str()))
        .map_or(0.0, |i| 1.0 / (i + 1) as f64)
}

#[test]
fn locate_beats_keyword_baseline_on_fixture_and_real_tasks() {
    let mut indexes: Vec<(&str, RepoIndex)> = Vec::new();
    for r in ["authapp", "shop", "self"] {
        indexes.push((r, RepoIndex::build(&root_of(r), None, &HashSet::new())));
    }
    let mut rows: Vec<Value> = Vec::new();
    let (mut l_rec, mut l_trec, mut l_mrr, mut b_rec, mut b_mrr) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut l_tokens, mut b_tokens, mut gold_tokens) = (0usize, 0usize, 0usize);
    let mut with_tests = 0usize;
    let k = 5;
    for c in CASES {
        let idx = &indexes.iter().find(|(r, _)| *r == c.repo).unwrap().1;
        for g in c.gold.iter().chain(c.gold_tests) {
            assert!(
                idx.file(g).is_some(),
                "gold file {g} missing from {}",
                c.repo
            );
        }
        let l = locate(idx, c.task, &Options::default());
        let files: Vec<String> = l.files.iter().map(|h| h.path.clone()).collect();
        let tests: Vec<String> = l.tests.iter().map(|h| h.path.clone()).collect();
        let base = baseline(idx, c.task);
        let base_src: Vec<String> = base
            .iter()
            .filter(|p| {
                idx.file(p)
                    .is_some_and(|f| f.role != harness_agent::repo::Role::Test)
            })
            .cloned()
            .collect();
        let lr = recall(&files, c.gold, k);
        let tr = recall(&tests, c.gold_tests, 4);
        let lm = reciprocal_rank(&files, c.gold);
        let br = recall(&base_src, c.gold, k);
        let bm = reciprocal_rank(&base_src, c.gold);
        l_rec += lr;
        l_mrr += lm;
        b_rec += br;
        b_mrr += bm;
        if !c.gold_tests.is_empty() {
            l_trec += tr;
            with_tests += 1;
        }
        l_tokens += l.read_tokens;
        // Baseline agent reads its top-5 files whole.
        b_tokens += base
            .iter()
            .take(k)
            .filter_map(|p| idx.file(p))
            .map(|f| f.tokens_estimate())
            .sum::<usize>();
        gold_tokens += c
            .gold
            .iter()
            .filter_map(|p| idx.file(p))
            .map(|f| f.tokens_estimate())
            .sum::<usize>();
        rows.push(json!({
            "repo": c.repo, "task": c.task,
            "locate": {"recall@5": lr, "testRecall@4": tr, "reciprocalRank": lm, "readTokens": l.read_tokens, "top": files.iter().take(5).collect::<Vec<_>>()},
            "baseline": {"recall@5": br, "reciprocalRank": bm, "top": base_src.iter().take(5).collect::<Vec<_>>()},
        }));
        eprintln!(
            "[{}] locate r@5={lr:.2} mrr={lm:.2} tests={tr:.2} tokens={} | baseline r@5={br:.2} mrr={bm:.2} | {}",
            c.repo, l.read_tokens, c.task
        );
    }
    let n = CASES.len() as f64;
    let summary = json!({
        "cases": CASES.len(),
        "locate": {"recall@5": l_rec / n, "mrr": l_mrr / n, "testRecall@4": l_trec / with_tests as f64, "readTokens": l_tokens},
        "baseline": {"recall@5": b_rec / n, "mrr": b_mrr / n, "readTokensTop5Whole": b_tokens},
        "goldTokens": gold_tokens,
        "indexed": indexes.iter().map(|(r, i)| json!({"repo": r, "files": i.files.len(), "symbols": i.symbol_count(), "buildMs": i.build_ms})).collect::<Vec<_>>(),
    });
    eprintln!("{}", serde_json::to_string_pretty(&summary).unwrap());
    if std::env::var("OHMYFAVE_WRITE_BENCH").is_ok() {
        let out = root_of("self").join("benchmarks/native-agent");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(
            out.join("localization.json"),
            serde_json::to_string_pretty(&json!({"summary": summary, "cases": rows})).unwrap()
                + "\n",
        )
        .unwrap();
    }
    assert!(l_rec / n >= 0.85, "locate recall@5 {:.2}", l_rec / n);
    assert!(l_mrr / n >= 0.85, "locate MRR {:.2}", l_mrr / n);
    assert!(
        l_trec / with_tests as f64 >= 0.8,
        "test recall {:.2}",
        l_trec / with_tests as f64
    );
    assert!(
        l_rec >= b_rec && l_mrr >= b_mrr,
        "locate must not be worse than the baseline"
    );
}
