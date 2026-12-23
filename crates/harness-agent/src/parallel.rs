//! Parallel execution engine: runs several subagent tasks as a dependency
//! graph and reports whether running them at the same time actually saved
//! time.
//!
//! - **Dependency scheduling**: a task starts when every task in its
//!   `after` list finished successfully, and gets their reports. A failed
//!   dependency skips its dependents. Cycles and unknown ids are rejected.
//! - **File ownership**: a task that writes lists the files it owns
//!   (`writes` globs); its gate denies writes anywhere else. Writers whose
//!   globs may overlap are ordered one after another (declared order), so
//!   two workers never change the same file at the same time. A writer
//!   that lists nothing owns the whole workspace and runs alone among
//!   writers. Read-only tasks (plan mode, read-only roles) never wait for
//!   ownership.
//! - **Worktree isolation**: in a git repository each writer works in its
//!   own worktree (HEAD plus the workspace's uncommitted changes). When it
//!   finishes, the files it changed inside its ownership are merged back:
//!   copied when the workspace file is unchanged since the worker started,
//!   three-way merged (`git merge-file`) when both changed, and reported as
//!   a conflict with a diff when the merge fails. Merges pass the caller's
//!   gate, are journaled (`undo` reverts them) and count as task edits.
//!   Outside git, writers share the workspace and ownership is enforced by
//!   the gate alone.
//! - **Quotas**: at most `maxWorkers` tasks at once; each worker has turn,
//!   token, cost and time limits; a batch token budget stops new tasks.
//! - **Measurement**: wall time against the sum of task times (what running
//!   them one after another would take), the critical path, and the peak
//!   concurrency. Speedup is sum / wall, not the number of workers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::glob::Glob;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Worktrees in a git repository, else the shared workspace.
    #[default]
    Auto,
    /// Always a worktree; fail when the workspace is not in git.
    Worktree,
    /// Writers share the workspace (ownership enforced by the gate only).
    Shared,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ParallelSettings {
    pub enabled: bool,
    /// Tasks running at the same time.
    pub max_workers: usize,
    /// Tasks in one batch.
    pub max_tasks: usize,
    pub isolation: Isolation,
    /// Turn limit per worker (`None`: the subagent limit).
    pub worker_max_turns: Option<u32>,
    pub worker_max_tokens: Option<u64>,
    pub worker_max_cost_usd: Option<f64>,
    /// Wall-clock limit per worker; the worker is aborted 30 s after it.
    pub worker_max_wall_secs: Option<u64>,
    /// No new task starts after the batch used this many tokens.
    pub batch_max_tokens: Option<u64>,
}

impl Default for ParallelSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_workers: 4,
            max_tasks: 8,
            isolation: Isolation::Auto,
            worker_max_turns: None,
            worker_max_tokens: None,
            worker_max_cost_usd: None,
            worker_max_wall_secs: Some(900),
            batch_max_tokens: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskSpec {
    pub id: String,
    pub prompt: String,
    pub agent: String,
    pub after: Vec<String>,
    /// Globs (relative to the workspace) the task owns.
    pub writes: Vec<String>,
    pub description: Option<String>,
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn str_list(v: Option<&Value>, what: &str, id: &str) -> Result<Vec<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("task {id}: {what} must be a list of strings"))
            })
            .collect(),
        Some(_) => Err(format!("task {id}: {what} must be a list of strings")),
    }
}

/// Parses the `tasks` argument.
pub fn parse_tasks(args: &Value, max_tasks: usize) -> Result<Vec<TaskSpec>, String> {
    let list = args
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or("tasks must be a list of {id, prompt, agent?, after?, writes?}")?;
    if list.len() < 2 {
        return Err("give at least two tasks; for one task use the task tool".into());
    }
    if list.len() > max_tasks {
        return Err(format!(
            "{} tasks is more than the limit of {max_tasks}; group related work",
            list.len()
        ));
    }
    let mut out: Vec<TaskSpec> = Vec::new();
    for (i, t) in list.iter().enumerate() {
        let id = t
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(String::from)
            .unwrap_or_else(|| format!("t{}", i + 1));
        if !valid_id(&id) {
            return Err(format!(
                "task id '{id}' must be 1-40 letters, digits, '-' or '_'"
            ));
        }
        if out.iter().any(|o| o.id == id) {
            return Err(format!("duplicate task id '{id}'"));
        }
        let prompt = t
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| format!("task {id} needs a prompt"))?
            .to_string();
        let agent = t
            .get("agent")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or("general")
            .to_string();
        let writes = str_list(t.get("writes"), "writes", &id)?;
        for w in &writes {
            if w.starts_with('/') || w.split('/').any(|c| c == "..") {
                return Err(format!(
                    "task {id}: writes must be relative to the workspace, not '{w}'"
                ));
            }
            Glob::new(w).map_err(|e| format!("task {id}: bad glob '{w}': {e}"))?;
        }
        out.push(TaskSpec {
            after: str_list(t.get("after"), "after", &id)?,
            writes,
            description: t
                .get("description")
                .and_then(Value::as_str)
                .map(String::from),
            id,
            prompt,
            agent,
        });
    }
    for t in &out {
        for a in &t.after {
            if a == &t.id {
                return Err(format!("task {} cannot run after itself", t.id));
            }
            if !out.iter().any(|o| &o.id == a) {
                return Err(format!("task {} runs after unknown task '{a}'", t.id));
            }
        }
    }
    Ok(out)
}

fn has_wildcard(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

fn literal_prefix(s: &str) -> &str {
    s.find(['*', '?', '[', '{']).map_or(s, |i| &s[..i])
}

/// Whether two ownership globs may match a common path. Conservative:
/// "maybe" counts as overlapping.
pub fn globs_overlap(a: &str, b: &str) -> bool {
    match (has_wildcard(a), has_wildcard(b)) {
        (false, false) => a.trim_end_matches('/') == b.trim_end_matches('/'),
        (true, false) => Glob::new(a).is_ok_and(|g| g.is_match(b)) || dir_like(b, a),
        (false, true) => globs_overlap(b, a),
        (true, true) => {
            let (pa, pb) = (literal_prefix(a), literal_prefix(b));
            pa.starts_with(pb) || pb.starts_with(pa)
        }
    }
}

/// `b` names a folder that the glob `a` reaches into (`src` vs `src/**`).
fn dir_like(b: &str, a: &str) -> bool {
    let b = b.trim_end_matches('/');
    a.starts_with(&format!("{b}/"))
}

/// Ownership sets overlap; an empty set owns everything.
pub fn owners_overlap(a: &[String], b: &[String]) -> bool {
    a.is_empty() || b.is_empty() || a.iter().any(|x| b.iter().any(|y| globs_overlap(x, y)))
}

/// An ordering edge the engine added.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImplicitEdge {
    pub before: String,
    pub after: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// Dependencies of each task (explicit and implicit), by index.
    pub deps: Vec<Vec<usize>>,
    /// Tasks in an order that respects `deps`.
    pub order: Vec<usize>,
    pub implicit: Vec<ImplicitEdge>,
    /// Most tasks that can run at the same time (widest level).
    pub width: usize,
}

fn reaches(deps: &[Vec<usize>], from: usize, to: usize) -> bool {
    // Is `to` an ancestor of `from`?
    let mut stack = vec![from];
    let mut seen = HashSet::new();
    while let Some(n) = stack.pop() {
        for &d in &deps[n] {
            if d == to {
                return true;
            }
            if seen.insert(d) {
                stack.push(d);
            }
        }
    }
    false
}

/// Builds the schedule. `writer[i]`: task i may change files.
pub fn plan(tasks: &[TaskSpec], writer: &[bool]) -> Result<Schedule, String> {
    let idx: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let mut deps: Vec<Vec<usize>> = tasks
        .iter()
        .map(|t| t.after.iter().map(|a| idx[a.as_str()]).collect())
        .collect();
    // Cycles in the declared graph.
    let order = topo(&deps).map_err(|cycle| {
        format!(
            "the tasks depend on each other in a cycle: {}",
            cycle
                .iter()
                .map(|&i| tasks[i].id.as_str())
                .collect::<Vec<_>>()
                .join(" → ")
        )
    })?;
    // Writers that may touch the same files run one after another, in
    // declared order, unless already ordered.
    let mut implicit = Vec::new();
    for j in 0..tasks.len() {
        for i in 0..j {
            if !(writer[i] && writer[j]) || !owners_overlap(&tasks[i].writes, &tasks[j].writes) {
                continue;
            }
            if reaches(&deps, j, i) || reaches(&deps, i, j) {
                continue;
            }
            // Keep the graph acyclic: if i must wait for j, j goes first.
            let (a, b) = (i, j);
            deps[b].push(a);
            let what = |t: &TaskSpec| {
                if t.writes.is_empty() {
                    "the whole workspace".to_string()
                } else {
                    t.writes.join(", ")
                }
            };
            implicit.push(ImplicitEdge {
                before: tasks[a].id.clone(),
                after: tasks[b].id.clone(),
                reason: format!(
                    "both may write the same files ({} / {})",
                    what(&tasks[a]),
                    what(&tasks[b])
                ),
            });
        }
    }
    let order = if implicit.is_empty() {
        order
    } else {
        topo(&deps).map_err(|_| "ownership ordering created a cycle".to_string())?
    };
    // Width: tasks per level of the longest dependency chain.
    let mut level = vec![0usize; tasks.len()];
    for &n in &order {
        level[n] = deps[n].iter().map(|&d| level[d] + 1).max().unwrap_or(0);
    }
    let mut per: BTreeMap<usize, usize> = BTreeMap::new();
    for l in &level {
        *per.entry(*l).or_default() += 1;
    }
    Ok(Schedule {
        width: per.values().copied().max().unwrap_or(0),
        deps,
        order,
        implicit,
    })
}

/// Kahn's algorithm; `Err` holds the tasks left in a cycle.
fn topo(deps: &[Vec<usize>]) -> Result<Vec<usize>, Vec<usize>> {
    let n = deps.len();
    let mut indeg: Vec<usize> = deps.iter().map(Vec::len).collect();
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, ds) in deps.iter().enumerate() {
        for &d in ds {
            users[d].push(i);
        }
    }
    let mut ready: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    ready.reverse();
    let mut out = Vec::with_capacity(n);
    while let Some(i) = ready.pop() {
        out.push(i);
        for &u in users[i].iter().rev() {
            indeg[u] -= 1;
            if indeg[u] == 0 {
                ready.push(u);
            }
        }
    }
    if out.len() == n {
        Ok(out)
    } else {
        Err((0..n).filter(|i| !out.contains(i)).collect())
    }
}

// ---- metrics -------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    pub wall_ms: u64,
    /// Sum of task durations: about what running them in order would take.
    pub sequential_ms: u64,
    /// Longest chain of dependent tasks: the best possible wall time.
    pub critical_path_ms: u64,
    /// sequential / wall.
    pub speedup: f64,
    pub saved_ms: u64,
    /// Most tasks that ran at the same time.
    pub peak_concurrency: usize,
    /// Most tasks the graph allows at the same time.
    pub width: usize,
    pub workers: usize,
}

/// One finished task's timing: (start, end) in ms since the batch start.
pub fn metrics(
    spans: &[Option<(u64, u64)>],
    deps: &[Vec<usize>],
    order: &[usize],
    wall_ms: u64,
    width: usize,
    workers: usize,
) -> Metrics {
    let dur: Vec<u64> = spans
        .iter()
        .map(|s| s.map_or(0, |(a, b)| b.saturating_sub(a)))
        .collect();
    let sequential_ms: u64 = dur.iter().sum();
    let mut cp = vec![0u64; spans.len()];
    for &n in order {
        cp[n] = dur[n] + deps[n].iter().map(|&d| cp[d]).max().unwrap_or(0);
    }
    let mut events: Vec<(u64, i32)> = spans
        .iter()
        .flatten()
        .flat_map(|&(a, b)| [(a, 1), (b, -1)])
        .collect();
    // Ends before starts at the same instant.
    events.sort_by_key(|&(t, d)| (t, d));
    let (mut cur, mut peak) = (0i32, 0i32);
    for (_, d) in events {
        cur += d;
        peak = peak.max(cur);
    }
    let wall = wall_ms.max(1);
    Metrics {
        wall_ms,
        sequential_ms,
        critical_path_ms: cp.into_iter().max().unwrap_or(0),
        speedup: (sequential_ms as f64 / wall as f64 * 100.0).round() / 100.0,
        saved_ms: sequential_ms.saturating_sub(wall_ms),
        peak_concurrency: peak.max(0) as usize,
        width,
        workers,
    }
}

// ---- isolation and merging ---------------------------------------------------------

/// A writer's private copy of the workspace.
pub struct Isolated {
    pub wt: crate::worktree::Worktree,
    /// Top folder of the main work tree.
    pub top: PathBuf,
    /// The workspace's folder relative to `top` ("" at the top).
    pub rel: String,
    /// Where the worker runs (the workspace's folder inside the worktree).
    pub cwd: PathBuf,
    /// Uncommitted files copied in, with their content (`None`: deleted).
    base_dirty: HashMap<String, Option<Vec<u8>>>,
}

const MAX_COPY_BYTES: u64 = 8 * 1024 * 1024;
/// Ignored dependency folders linked into a worktree so builds and tests work.
const LINK_DIRS: &[&str] = &["node_modules", ".venv", "venv"];

impl Isolated {
    /// A worktree at HEAD with the workspace's uncommitted changes applied.
    pub async fn create(workspace: &Path) -> Result<Isolated, String> {
        let top = crate::worktree::toplevel(workspace)
            .ok_or("the workspace is not in a git repository")?;
        let top = crate::tools::strip_verbatim_prefix(std::fs::canonicalize(&top).unwrap_or(top));
        let rel = workspace
            .strip_prefix(&top)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let dirty = crate::worktree::dirty_files(workspace)
            .await
            .ok_or("git status failed")?;
        let parent = std::env::temp_dir().join("ohmyfave-parallel");
        let wt = crate::worktree::Worktree::create(&top, None, &parent)?;
        let mut base_dirty = HashMap::new();
        for p in dirty {
            if p.starts_with(".ohmyfave/") || p.contains("/.ohmyfave/") {
                continue;
            }
            let src = top.join(&p);
            let dst = wt.path.join(&p);
            match std::fs::metadata(&src) {
                Ok(m) if m.is_file() && m.len() <= MAX_COPY_BYTES => {
                    let bytes = std::fs::read(&src).map_err(|e| format!("{p}: {e}"))?;
                    if let Some(d) = dst.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    std::fs::write(&dst, &bytes).map_err(|e| format!("{p}: {e}"))?;
                    base_dirty.insert(p, Some(bytes));
                }
                Ok(_) => {}
                Err(_) => {
                    let _ = std::fs::remove_file(&dst);
                    base_dirty.insert(p, None);
                }
            }
        }
        let cwd = if rel.is_empty() {
            wt.path.clone()
        } else {
            wt.path.join(&rel)
        };
        let _ = std::fs::create_dir_all(&cwd);
        #[cfg(unix)]
        for d in LINK_DIRS {
            let src = workspace.join(d);
            let dst = cwd.join(d);
            if src.is_dir() && !dst.exists() {
                let _ = std::os::unix::fs::symlink(&src, &dst);
            }
        }
        Ok(Isolated {
            wt,
            top,
            rel,
            cwd,
            base_dirty,
        })
    }

    fn base(&self, p: &str) -> Option<Vec<u8>> {
        match self.base_dirty.get(p) {
            Some(b) => b.clone(),
            None => crate::worktree::head_blob(&self.top, p),
        }
    }

    /// Files the worker changed, relative to the workspace (paths outside
    /// it are returned with a leading `../`-free top-relative form in the
    /// second list).
    pub fn changes(&self) -> (Vec<Change>, Vec<String>) {
        let mut paths: Vec<String> = self.wt.changed_files();
        paths.extend(self.base_dirty.keys().cloned());
        paths.sort();
        paths.dedup();
        let mut inside = Vec::new();
        let mut outside = Vec::new();
        for p in paths {
            if LINK_DIRS
                .iter()
                .any(|d| p.ends_with(&format!("/{d}")) || p == *d)
            {
                continue;
            }
            let theirs = std::fs::read(self.wt.path.join(&p)).ok();
            let base = self.base(&p);
            if theirs == base {
                continue;
            }
            let ws_rel = if self.rel.is_empty() {
                Some(p.clone())
            } else {
                p.strip_prefix(&format!("{}/", self.rel)).map(String::from)
            };
            match ws_rel {
                Some(r) => inside.push(Change {
                    top_rel: p,
                    rel: r,
                    base,
                    theirs,
                }),
                None => outside.push(p),
            }
        }
        (inside, outside)
    }
}

/// One file a worker changed.
#[derive(Debug, Clone)]
pub struct Change {
    pub top_rel: String,
    /// Relative to the workspace.
    pub rel: String,
    pub base: Option<Vec<u8>>,
    pub theirs: Option<Vec<u8>>,
}

/// What to do with one changed file.
#[derive(Debug, Clone, PartialEq)]
pub enum MergeAction {
    Write(Vec<u8>),
    Delete,
    /// Already identical.
    Nothing,
    /// Both sides changed and the merge failed: the reason.
    Conflict(String),
    /// Both changed; merged cleanly.
    Merged(Vec<u8>),
}

/// Decides the merge of one file from (base, workspace now, worker's).
pub fn merge_action(
    base: Option<&[u8]>,
    ours: Option<&[u8]>,
    theirs: Option<&[u8]>,
) -> MergeAction {
    if ours == theirs {
        return MergeAction::Nothing;
    }
    if ours == base {
        return match theirs {
            Some(t) => MergeAction::Write(t.to_vec()),
            None => MergeAction::Delete,
        };
    }
    match (base, ours, theirs) {
        (Some(b), Some(o), Some(t)) => match three_way(o, b, t) {
            Ok(m) => MergeAction::Merged(m),
            Err(e) => MergeAction::Conflict(e),
        },
        (_, None, _) => {
            MergeAction::Conflict("the workspace deleted the file while the task changed it".into())
        }
        (_, _, None) => {
            MergeAction::Conflict("the task deleted a file the workspace changed".into())
        }
        (None, Some(_), Some(_)) => {
            MergeAction::Conflict("both created the file with different content".into())
        }
    }
}

/// `git merge-file`: our and their changes to `base`. `Err` on conflicts
/// or binary content.
pub fn three_way(ours: &[u8], base: &[u8], theirs: &[u8]) -> Result<Vec<u8>, String> {
    if [ours, base, theirs]
        .iter()
        .any(|b| b.contains(&0) || std::str::from_utf8(b).is_err())
    {
        return Err("binary file changed on both sides".into());
    }
    let dir =
        std::env::temp_dir().join(format!("ohmyfave-merge-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let write = |name: &str, b: &[u8]| -> Result<PathBuf, String> {
        let p = dir.join(name);
        std::fs::write(&p, b).map_err(|e| e.to_string())?;
        Ok(p)
    };
    let result = (|| {
        let (o, b, t) = (
            write("ours", ours)?,
            write("base", base)?,
            write("theirs", theirs)?,
        );
        let out = std::process::Command::new("git")
            .args([
                "merge-file",
                "-p",
                "--quiet",
                "-L",
                "workspace",
                "-L",
                "base",
                "-L",
                "task",
            ])
            .args([&o, &b, &t])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run git merge-file: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(out.stdout),
            Some(n) if n > 0 => Err(format!("{n} conflicting hunk(s)")),
            _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Writes bytes atomically (temp file and rename), creating folders.
pub fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.ohmyfave-merge-{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    std::fs::write(&tmp, bytes)?;
    if let Some(p) = perms {
        let _ = std::fs::set_permissions(&tmp, p);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Whether `rel` is inside a task's ownership (empty: everything).
pub fn owns(writes: &[String], rel: &str) -> bool {
    writes.is_empty()
        || writes
            .iter()
            .any(|g| Glob::new(g).is_ok_and(|g| g.is_match(rel)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tasks(v: Value) -> Vec<TaskSpec> {
        parse_tasks(&json!({ "tasks": v }), 8).unwrap()
    }

    #[test]
    fn parses_and_validates_tasks() {
        let t = tasks(json!([
            {"id": "be", "prompt": "inspect backend", "agent": "explore"},
            {"prompt": "fix", "writes": "src/**", "after": ["be"]}
        ]));
        assert_eq!((t[1].id.as_str(), t[1].agent.as_str()), ("t2", "general"));
        assert_eq!(t[1].writes, ["src/**"]);
        let err = |v: Value| parse_tasks(&json!({ "tasks": v }), 3).unwrap_err();
        assert!(err(json!([{"prompt": "a"}])).contains("at least two"));
        assert!(
            err(json!([{"prompt": "a"}, {"prompt": "b"}, {"prompt": "c"}, {"prompt": "d"}]))
                .contains("limit of 3")
        );
        assert!(
            err(json!([{"id": "a", "prompt": "x"}, {"id": "a", "prompt": "y"}]))
                .contains("duplicate")
        );
        assert!(
            err(json!([{"id": "a", "prompt": "x", "after": ["zz"]}, {"prompt": "y"}]))
                .contains("unknown task 'zz'")
        );
        assert!(
            err(json!([{"id": "a", "prompt": "x", "after": ["a"]}, {"prompt": "y"}]))
                .contains("after itself")
        );
        assert!(
            err(json!([{"prompt": "x", "writes": ["../etc/*"]}, {"prompt": "y"}]))
                .contains("relative")
        );
        assert!(err(json!([{"prompt": " "}, {"prompt": "y"}])).contains("needs a prompt"));
    }

    #[test]
    fn glob_overlap_is_conservative() {
        assert!(!globs_overlap("src/auth/**", "src/api/**"));
        assert!(globs_overlap("src/**", "src/auth/login.rs"));
        assert!(globs_overlap("src/auth/*.rs", "src/auth/login.rs"));
        assert!(!globs_overlap("src/auth/*.rs", "src/api/x.rs"));
        assert!(
            globs_overlap("**/*.md", "docs/**"),
            "unknown: assume overlap"
        );
        assert!(!globs_overlap("a.rs", "b.rs"));
        assert!(globs_overlap("src", "src/**"));
        assert!(
            owners_overlap(&[], &["x".into()]),
            "no list owns everything"
        );
    }

    #[test]
    fn plan_orders_overlapping_writers_and_rejects_cycles() {
        let t = tasks(json!([
            {"id": "be", "prompt": "a", "writes": ["server/**"]},
            {"id": "fe", "prompt": "b", "writes": ["web/**"]},
            {"id": "tests", "prompt": "c", "writes": ["server/tests/**", "web/tests/**"]},
            {"id": "look", "prompt": "d", "agent": "explore"}
        ]));
        let s = plan(&t, &[true, true, true, false]).unwrap();
        // tests overlaps both writers: it runs after be and fe.
        assert_eq!(s.deps[2], [0, 1]);
        assert_eq!(s.implicit.len(), 2);
        assert!(
            s.implicit[0].reason.contains("server/** / server/tests/**"),
            "{:?}",
            s.implicit
        );
        assert_eq!(s.width, 3, "be, fe and look at once");
        assert!(s.deps[3].is_empty(), "readers never wait for ownership");
        let pos = |i: usize| s.order.iter().position(|&x| x == i).unwrap();
        assert!(pos(0) < pos(2) && pos(1) < pos(2));
        // Explicit order is kept and not duplicated.
        let t =
            tasks(json!([{"id": "a", "prompt": "x"}, {"id": "b", "prompt": "y", "after": ["a"]}]));
        let s = plan(&t, &[true, true]).unwrap();
        assert!(s.implicit.is_empty() && s.width == 1);
        let t = tasks(
            json!([{"id": "a", "prompt": "x", "after": ["b"]}, {"id": "b", "prompt": "y", "after": ["a"]}]),
        );
        assert!(
            plan(&t, &[false, false])
                .unwrap_err()
                .contains("cycle: a → b")
        );
    }

    #[test]
    fn metrics_measure_time_saved() {
        // a and b in parallel (0-300, 0-300), c after both (300-400).
        let spans = [Some((0, 300)), Some((0, 300)), Some((300, 400))];
        let deps = vec![vec![], vec![], vec![0, 1]];
        let m = metrics(&spans, &deps, &[0, 1, 2], 410, 2, 4);
        assert_eq!(
            (m.sequential_ms, m.critical_path_ms, m.peak_concurrency),
            (700, 400, 2)
        );
        assert_eq!(m.speedup, 1.71);
        assert_eq!(m.saved_ms, 290);
        let serial = metrics(
            &[Some((0, 100)), Some((100, 200))],
            &[vec![], vec![0]],
            &[0, 1],
            200,
            1,
            4,
        );
        assert_eq!(
            (serial.speedup, serial.peak_concurrency, serial.saved_ms),
            (1.0, 1, 0)
        );
    }

    #[test]
    fn merge_decisions_and_three_way_merges() {
        use MergeAction::*;
        let (b, o, t) = (&b"a\nb\nc\n"[..], &b"a\nb\nc\n"[..], &b"a\nB\nc\n"[..]);
        assert_eq!(merge_action(Some(b), Some(o), Some(t)), Write(t.to_vec()));
        assert_eq!(merge_action(Some(b), Some(b), None), Delete);
        assert_eq!(merge_action(None, None, Some(t)), Write(t.to_vec()));
        assert_eq!(merge_action(Some(b), Some(t), Some(t)), Nothing);
        if crate::lsp::which("git").is_none() {
            return;
        }
        let base = b"1\n2\n3\n4\n5\n6\n7\n8\n";
        let ours = b"1 ours\n2\n3\n4\n5\n6\n7\n8\n";
        let theirs = b"1\n2\n3\n4\n5\n6\n7\n8 theirs\n";
        assert_eq!(
            merge_action(Some(base), Some(ours), Some(theirs)),
            Merged(b"1 ours\n2\n3\n4\n5\n6\n7\n8 theirs\n".to_vec())
        );
        let clash = b"1 theirs\n2\n3\n4\n5\n6\n7\n8\n";
        assert!(
            matches!(merge_action(Some(base), Some(ours), Some(clash)), Conflict(e) if e.contains("1 conflicting"))
        );
        assert!(matches!(merge_action(Some(b), None, Some(t)), Conflict(_)));
        assert!(matches!(three_way(b"\0", b"x", b"y"), Err(e) if e.contains("binary")));
    }
}
