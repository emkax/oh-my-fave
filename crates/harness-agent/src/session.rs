//! Sessions as append-only JSONL trees, compatible with Pi's v3 format:
//! a `session` header line, then entries linked by `id` / `parentId`.
//! The active branch is the path from the root to the current leaf;
//! branching just moves the leaf, so old branches stay in the file.
//!
//! File location: `<agent_dir>/sessions/--<cwd with / replaced by ->--/<timestamp>_<id>.jsonl`.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{AgentError, Result};
use crate::model::ThinkingLevel;
use crate::types::{Content, Message};

pub const SESSION_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EntryData {
    Message {
        message: Message,
    },
    #[serde(rename_all = "camelCase")]
    ModelChange {
        provider: String,
        model_id: String,
    },
    #[serde(rename_all = "camelCase")]
    ThinkingLevelChange {
        thinking_level: ThinkingLevel,
    },
    #[serde(rename_all = "camelCase")]
    Compaction {
        summary: String,
        first_kept_entry_id: Option<String>,
        tokens_before: u64,
        #[serde(default)]
        read_files: Vec<String>,
        #[serde(default)]
        modified_files: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    BranchSummary {
        summary: String,
        from_id: String,
    },
    #[serde(rename_all = "camelCase")]
    SessionInfo {
        name: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Label {
        target_id: String,
        label: Option<String>,
    },
    /// Extension data (Pi's `custom` entry): `customType` names the owner.
    #[serde(rename_all = "camelCase")]
    Custom {
        custom_type: String,
        #[serde(default)]
        data: Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: String,
    #[serde(flatten)]
    pub data: EntryData,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TreeNode {
    pub entry: Entry,
    pub children: Vec<TreeNode>,
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub path: PathBuf,
    pub id: String,
    pub name: Option<String>,
    pub modified: std::time::SystemTime,
    pub message_count: usize,
    pub first_prompt: String,
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn sessions_dir(agent_dir: &Path, cwd: &Path) -> PathBuf {
    let raw = cwd.to_string_lossy();
    let normalized = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    let slug: String = normalized
        .trim_start_matches(['/', '\\'])
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '?' | '*' | '"' | '<' | '>' | '|') {
                '-'
            } else {
                c
            }
        })
        .collect();
    agent_dir.join("sessions").join(format!("--{slug}--"))
}

pub struct Session {
    pub header: Header,
    pub entries: Vec<Entry>,
    pub leaf: Option<String>,
    /// `None` for in-memory sessions (`--no-session`).
    pub path: Option<PathBuf>,
    index: HashMap<String, usize>,
}

impl Session {
    pub fn in_memory(cwd: &Path) -> Self {
        Self {
            header: Header {
                kind: "session".into(),
                version: SESSION_VERSION,
                id: uuid::Uuid::new_v4().to_string(),
                timestamp: now_iso(),
                cwd: cwd.to_string_lossy().into_owned(),
                parent_session: None,
            },
            entries: Vec::new(),
            leaf: None,
            path: None,
            index: HashMap::new(),
        }
    }

    pub fn create(dir: &Path, cwd: &Path) -> Result<Self> {
        let mut s = Self::in_memory(cwd);
        std::fs::create_dir_all(dir)?;
        let stamp = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%S-%3fZ");
        let path = dir.join(format!("{stamp}_{}.jsonl", s.header.id));
        std::fs::write(&path, serde_json::to_string(&s.header)? + "\n")?;
        s.path = Some(path);
        Ok(s)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let first = lines
            .next()
            .ok_or_else(|| AgentError::Session(format!("{} is empty", path.display())))?;
        let header: Header = serde_json::from_str(first)
            .map_err(|e| AgentError::Session(format!("{}: bad header: {e}", path.display())))?;
        let mut s = Self {
            header,
            entries: Vec::new(),
            leaf: None,
            path: Some(path.to_path_buf()),
            index: HashMap::new(),
        };
        for line in lines {
            // Skip entry types we do not know (written by other tools) instead of failing.
            if let Ok(e) = serde_json::from_str::<Entry>(line) {
                s.leaf = Some(e.id.clone());
                s.index.insert(e.id.clone(), s.entries.len());
                s.entries.push(e);
            }
        }
        Ok(s)
    }

    pub fn id(&self) -> &str {
        &self.header.id
    }

    fn persist(&self, e: &Entry) -> Result<()> {
        if let Some(p) = &self.path {
            let mut f = OpenOptions::new().append(true).open(p)?;
            f.write_all((serde_json::to_string(e)? + "\n").as_bytes())?;
        }
        Ok(())
    }

    /// Appends an entry as a child of the current leaf and moves the leaf to it.
    pub fn append(&mut self, data: EntryData) -> Result<String> {
        let e = Entry {
            id: new_id(),
            parent_id: self.leaf.clone(),
            timestamp: now_iso(),
            data,
        };
        self.persist(&e)?;
        let id = e.id.clone();
        self.index.insert(id.clone(), self.entries.len());
        self.entries.push(e);
        self.leaf = Some(id.clone());
        Ok(id)
    }

    pub fn append_message(&mut self, m: &Message) -> Result<String> {
        self.append(EntryData::Message { message: m.clone() })
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.index.get(id).map(|&i| &self.entries[i])
    }

    /// Entries on the path from the root to `leaf` (inclusive), in order.
    pub fn path_to(&self, leaf: Option<&str>) -> Vec<&Entry> {
        let mut out = Vec::new();
        let mut cur = leaf.and_then(|id| self.get(id));
        while let Some(e) = cur {
            out.push(e);
            cur = e.parent_id.as_deref().and_then(|p| self.get(p));
        }
        out.reverse();
        out
    }

    pub fn branch(&self) -> Vec<&Entry> {
        self.path_to(self.leaf.as_deref())
    }

    /// Moves the leaf. New entries then branch off from `id`.
    pub fn set_leaf(&mut self, id: Option<&str>) -> Result<()> {
        if let Some(id) = id
            && self.get(id).is_none()
        {
            return Err(AgentError::Session(format!("no entry with id {id}")));
        }
        self.leaf = id.map(String::from);
        Ok(())
    }

    /// Messages the model should see: the latest compaction summary on the
    /// branch, then messages from its first kept entry onwards.
    pub fn context_messages(&self) -> Vec<Message> {
        let branch = self.branch();
        let last_compaction = branch
            .iter()
            .rposition(|e| matches!(e.data, EntryData::Compaction { .. }));
        let mut out = Vec::new();
        let mut from = 0;
        if let Some(ci) = last_compaction
            && let EntryData::Compaction {
                summary,
                first_kept_entry_id,
                ..
            } = &branch[ci].data
        {
            out.push(summary_message(summary));
            from = first_kept_entry_id
                .as_deref()
                .and_then(|id| branch.iter().position(|e| e.id == id))
                .unwrap_or(ci + 1);
        }
        for (i, e) in branch.iter().enumerate().skip(from) {
            if Some(i) == last_compaction {
                continue;
            }
            match &e.data {
                EntryData::Message { message } => out.push(message.clone()),
                EntryData::BranchSummary { summary, .. } => out.push(Message::user(format!("<branch-summary>\nThe conversation returned here from another branch. Summary of that branch:\n{summary}\n</branch-summary>"))),
                _ => {}
            }
        }
        out
    }

    /// The latest `custom` entry of `custom_type` on the active branch.
    pub fn latest_custom(&self, custom_type: &str) -> Option<Value> {
        self.branch().iter().rev().find_map(|e| match &e.data {
            EntryData::Custom {
                custom_type: t,
                data,
            } if t == custom_type => Some(data.clone()),
            _ => None,
        })
    }

    /// All messages on the branch, ignoring compaction (for display and export).
    pub fn all_messages(&self) -> Vec<Message> {
        self.branch()
            .iter()
            .filter_map(|e| match &e.data {
                EntryData::Message { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn name(&self) -> Option<String> {
        self.entries.iter().rev().find_map(|e| match &e.data {
            EntryData::SessionInfo { name } => Some(name.clone()),
            _ => None,
        })?
    }

    /// User messages on the branch, for `/fork` pickers: (entry id, text).
    pub fn user_messages(&self) -> Vec<(String, String)> {
        self.branch()
            .iter()
            .filter_map(|e| match &e.data {
                EntryData::Message {
                    message: m @ Message::User(_),
                } => Some((e.id.clone(), m.plain_text())),
                _ => None,
            })
            .collect()
    }

    pub fn tree(&self) -> Vec<TreeNode> {
        let mut children: HashMap<Option<&str>, Vec<&Entry>> = HashMap::new();
        for e in &self.entries {
            let parent = e
                .parent_id
                .as_deref()
                .filter(|p| self.index.contains_key(*p));
            children.entry(parent).or_default().push(e);
        }
        fn build(e: &Entry, children: &HashMap<Option<&str>, Vec<&Entry>>) -> TreeNode {
            let kids = children
                .get(&Some(e.id.as_str()))
                .map(|v| v.iter().map(|c| build(c, children)).collect())
                .unwrap_or_default();
            TreeNode {
                entry: e.clone(),
                children: kids,
            }
        }
        children
            .get(&None)
            .map(|roots| roots.iter().map(|r| build(r, &children)).collect())
            .unwrap_or_default()
    }

    /// New session file containing the branch up to (but excluding) `before`,
    /// or the whole current branch when `before` is `None`.
    pub fn fork(&self, dir: &Path, before: Option<&str>) -> Result<Session> {
        let mut out = Session::create(dir, Path::new(&self.header.cwd))?;
        out.header.parent_session = self.path.as_ref().map(|p| p.to_string_lossy().into_owned());
        if let Some(p) = &out.path {
            std::fs::write(p, serde_json::to_string(&out.header)? + "\n")?;
        }
        for e in self.branch() {
            if Some(e.id.as_str()) == before {
                break;
            }
            out.append(e.data.clone())?;
        }
        Ok(out)
    }

    pub fn to_markdown(&self) -> String {
        let mut out = format!(
            "# Session {}\n\n- Directory: `{}`\n- Started: {}\n",
            self.header.id, self.header.cwd, self.header.timestamp
        );
        if let Some(n) = self.name() {
            out.push_str(&format!("- Name: {n}\n"));
        }
        for e in self.branch() {
            match &e.data {
                EntryData::Message { message } => match message {
                    Message::User(_) => {
                        out.push_str(&format!("\n## User\n\n{}\n", message.plain_text()))
                    }
                    Message::Assistant(a) => {
                        out.push_str("\n## Assistant\n\n");
                        for c in &a.content {
                            match c {
                                Content::Text { text } => out.push_str(&format!("{text}\n")),
                                Content::Thinking { thinking, .. } if !thinking.is_empty() => {
                                    out.push_str(&format!("<details><summary>Thinking</summary>\n\n{thinking}\n\n</details>\n"));
                                }
                                Content::ToolCall(tc) => out.push_str(&format!(
                                    "\n**Tool call** `{}`\n\n```json\n{}\n```\n",
                                    tc.name,
                                    serde_json::to_string_pretty(&tc.arguments).unwrap_or_default()
                                )),
                                _ => {}
                            }
                        }
                    }
                    Message::ToolResult(t) => {
                        let body = t.text();
                        let body: String = if body.len() > 4000 {
                            format!(
                                "{}\n… [{} more bytes]",
                                &body[..body
                                    .char_indices()
                                    .take_while(|(i, _)| *i < 4000)
                                    .last()
                                    .map_or(0, |(i, c)| i + c.len_utf8())],
                                body.len() - 4000
                            )
                        } else {
                            body
                        };
                        out.push_str(&format!(
                            "\n**Result** `{}`{}\n\n```\n{}\n```\n",
                            t.tool_name,
                            if t.is_error { " (error)" } else { "" },
                            body
                        ));
                    }
                },
                EntryData::Compaction {
                    summary,
                    tokens_before,
                    ..
                } => out.push_str(&format!(
                    "\n---\n\n*Compacted {tokens_before} tokens.*\n\n{summary}\n\n---\n"
                )),
                EntryData::ModelChange { provider, model_id } => {
                    out.push_str(&format!("\n*Model changed to {provider}/{model_id}.*\n"))
                }
                _ => {}
            }
        }
        out
    }
}

pub fn summary_message(summary: &str) -> Message {
    Message::user(format!(
        "<summary>\nThe conversation history before this point was compacted into the following summary:\n\n{summary}\n</summary>"
    ))
}

/// Sessions in `dir`, newest first.
pub fn list_sessions(dir: &Path) -> Vec<SessionInfo> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<SessionInfo> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| {
            let s = Session::open(&p).ok()?;
            let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
            let msgs = s.all_messages();
            let first_prompt = msgs
                .iter()
                .find(|m| m.role() == "user")
                .map(|m| m.plain_text().chars().take(120).collect())
                .unwrap_or_default();
            Some(SessionInfo {
                id: s.header.id.clone(),
                name: s.name(),
                modified,
                message_count: msgs.len(),
                first_prompt,
                path: p,
            })
        })
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.modified));
    out
}

pub fn tree_json(nodes: &[TreeNode]) -> Value {
    json!(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-sess-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn appends_reloads_branches_and_forks() {
        let dir = tmp();
        let mut s = Session::create(&dir, Path::new("/work/proj")).unwrap();
        let u1 = s.append_message(&Message::user("first")).unwrap();
        s.append_message(&Message::user("answer one")).unwrap();
        let u2 = s.append_message(&Message::user("second")).unwrap();
        s.append(EntryData::SessionInfo {
            name: Some("demo".into()),
        })
        .unwrap();
        assert_eq!(s.all_messages().len(), 3);

        // Branch: go back to before "second" and continue differently.
        let before_u2 = s.get(&u2).unwrap().parent_id.clone();
        s.set_leaf(before_u2.as_deref()).unwrap();
        s.append_message(&Message::user("second, take two"))
            .unwrap();
        let texts: Vec<String> = s.all_messages().iter().map(Message::plain_text).collect();
        assert_eq!(texts, ["first", "answer one", "second, take two"]);
        assert_eq!(s.entries.len(), 5, "the old branch is still stored");

        let path = s.path.clone().unwrap();
        let reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened
                .all_messages()
                .iter()
                .map(Message::plain_text)
                .collect::<Vec<_>>(),
            texts
        );
        assert_eq!(reopened.name().as_deref(), Some("demo"));
        assert_eq!(reopened.tree().len(), 1);
        assert_eq!(
            reopened.tree()[0].children[0].children.len(),
            2,
            "two branches after 'answer one'"
        );

        let fork = reopened
            .fork(&dir, Some(&reopened.user_messages()[2].0))
            .unwrap();
        assert_eq!(fork.all_messages().len(), 2);
        assert!(fork.header.parent_session.is_some());
        assert_eq!(list_sessions(&dir).len(), 2);
        assert!(s.set_leaf(Some("nope")).is_err());
        let md = reopened.to_markdown();
        assert!(md.contains("## User\n\nsecond, take two"));
        let _ = u1;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn context_uses_latest_compaction_summary_and_kept_entries() {
        let mut s = Session::in_memory(Path::new("/w"));
        s.append_message(&Message::user("old 1")).unwrap();
        s.append_message(&Message::user("old 2")).unwrap();
        let keep = s.append_message(&Message::user("kept")).unwrap();
        s.append(EntryData::Compaction {
            summary: "S1".into(),
            first_kept_entry_id: Some(keep),
            tokens_before: 1000,
            read_files: vec![],
            modified_files: vec![],
        })
        .unwrap();
        s.append_message(&Message::user("after")).unwrap();
        let ctx: Vec<String> = s
            .context_messages()
            .iter()
            .map(Message::plain_text)
            .collect();
        assert_eq!(ctx.len(), 3);
        assert!(ctx[0].contains("S1"));
        assert_eq!(&ctx[1..], ["kept", "after"]);
        assert_eq!(s.all_messages().len(), 4, "display still shows everything");
    }

    #[test]
    fn header_and_entries_use_pi_field_names_and_unknown_lines_are_skipped() {
        let dir = tmp();
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.append(EntryData::ModelChange {
            provider: "anthropic".into(),
            model_id: "claude-sonnet-4-5".into(),
        })
        .unwrap();
        let path = s.path.clone().unwrap();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"custom","id":"zz","parentId":null,"timestamp":"t","data":{{}}}}"#
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["version"], 3);
        assert_eq!(lines[1]["type"], "model_change");
        assert_eq!(lines[1]["modelId"], "claude-sonnet-4-5");
        assert!(lines[1]["parentId"].is_null());
        assert_eq!(Session::open(&path).unwrap().entries.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
