use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use chrono::{DateTime, Utc};
use harness_context::{
    CatalogToolSchema, CompactionCheckpoint, RoleToolLoadout, SkillRegistry, TaskContextManifest,
    build_role_loadout, rehydrate_messages_with_checkpoint,
};
use harness_core::{HarnessError, Result, Role};
use harness_mcp::McpRegistry;
use harness_policy::{Redactor, RoleProfile};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::factory::{BridgeToolDescriptor, RuntimeGatewayHooks};
use crate::protocol::RuntimeSessionMetadata;

const DEFAULT_SKILL_SEARCH_BUDGET_TOKENS: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolActivationRecord {
    pub tool_name: String,
    pub server_id: String,
    pub role: Role,
    pub reason: String,
    pub activated_at_utc: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolUsageTelemetry {
    pub tool_searches: u64,
    pub tool_activations: u64,
    pub skill_searches: u64,
    pub skill_loads: u64,
    pub compaction_checkpoints: u64,
    pub direct_estimated_tokens: usize,
    pub full_baseline_estimated_tokens: usize,
    pub loaded_skills: Vec<String>,
    pub activation_history: Vec<ToolActivationRecord>,
}

impl ToolUsageTelemetry {
    pub fn estimated_schema_reduction_percent(&self) -> f64 {
        if self.full_baseline_estimated_tokens == 0 {
            return 0.0;
        }
        let base = self.full_baseline_estimated_tokens as f64;
        ((base - self.direct_estimated_tokens as f64) / base) * 100.0
    }
}

/// Converts every approved tool in `McpRegistry` into `CatalogToolSchema` entries.
pub fn catalog_from_mcp_registry(
    registry: &McpRegistry,
    frequent_tool_names: &BTreeSet<String>,
) -> Vec<CatalogToolSchema> {
    let mut catalog = Vec::new();
    for server in registry.list_servers() {
        for tool in &server.tools {
            let mut tags: Vec<String> = tool
                .name
                .split('_')
                .map(|part| part.to_ascii_lowercase())
                .collect();
            tags.push(server.id.to_ascii_lowercase());
            if let Ok(cap_v) = serde_json::to_value(tool.required_capability)
                && let Some(cap_s) = cap_v.as_str()
            {
                tags.push(cap_s.to_string());
            }
            let input_schema: Value =
                serde_json::from_str(&tool.input_schema_json).unwrap_or_else(|_| json!({}));
            catalog.push(CatalogToolSchema {
                server_id: server.id.clone(),
                name: tool.name.clone(),
                description: tool.description.clone(),
                input_schema,
                required_capability: tool.required_capability,
                allowed_roles: tool.allowed_roles.clone(),
                is_frequent: frequent_tool_names.contains(&tool.name),
                tags,
            });
        }
    }
    catalog
}

/// Live Phase-2 `RuntimeGatewayHooks` enforcing dynamic tool exposure, context manifests,
/// revision fail-closed checks, and structured compaction checkpoints.
pub struct LiveRuntimeHooks {
    session_meta: RuntimeSessionMetadata,
    role: Role,
    profile: RoleProfile,
    skill_registry: SkillRegistry,
    loadout: Mutex<RoleToolLoadout>,
    control_tools: Vec<BridgeToolDescriptor>,
    manifest: Mutex<TaskContextManifest>,
    checkpoint: Mutex<Option<CompactionCheckpoint>>,
    changed_paths: Mutex<Vec<String>>,
    verification_commands: Mutex<Vec<String>>,
    expected_policy_revision: AtomicU32,
    expected_ticket_revision: Mutex<Option<u32>>,
    telemetry: Mutex<ToolUsageTelemetry>,
    redactor: Redactor,
}

impl LiveRuntimeHooks {
    pub fn new(
        session_meta: RuntimeSessionMetadata,
        profile: RoleProfile,
        mcp_registry: &McpRegistry,
        skill_registry: SkillRegistry,
        manifest: TaskContextManifest,
        initial_direct_tools: Option<&BTreeSet<String>>,
        redactor: Redactor,
    ) -> Result<Self> {
        let frequent = initial_direct_tools.cloned().unwrap_or_default();
        let catalog = catalog_from_mcp_registry(mcp_registry, &frequent);
        let mut loadout = build_role_loadout(session_meta.role, &profile, &catalog, 6);

        // If caller specified exact initial direct tools (for lean initial active sets), partition
        // strictly within already role-eligible tools without ever expanding access.
        if let Some(explicit_direct) = initial_direct_tools {
            let mut combined = Vec::new();
            combined.extend(loadout.direct_tools);
            combined.extend(loadout.deferred_tools);
            let mut direct = Vec::new();
            let mut deferred = Vec::new();
            for tool in combined {
                if explicit_direct.contains(&tool.name) {
                    direct.push(tool);
                } else {
                    deferred.push(tool);
                }
            }
            loadout.direct_estimated_tokens =
                direct.iter().map(|t| t.estimated_schema_tokens()).sum();
            loadout.direct_tools = direct;
            loadout.deferred_tools = deferred;
        }

        let initial_policy_rev = manifest.policy_revision;
        let initial_ticket_rev = manifest.ticket_revision;
        let telemetry = ToolUsageTelemetry {
            direct_estimated_tokens: loadout.direct_estimated_tokens,
            full_baseline_estimated_tokens: loadout.full_baseline_estimated_tokens,
            ..Default::default()
        };

        Ok(Self {
            role: session_meta.role,
            session_meta,
            profile,
            skill_registry,
            loadout: Mutex::new(loadout),
            control_tools: default_control_tool_descriptors(),
            manifest: Mutex::new(manifest),
            checkpoint: Mutex::new(None),
            changed_paths: Mutex::new(Vec::new()),
            verification_commands: Mutex::new(Vec::new()),
            expected_policy_revision: AtomicU32::new(initial_policy_rev),
            expected_ticket_revision: Mutex::new(initial_ticket_rev),
            telemetry: Mutex::new(telemetry),
            redactor,
        })
    }

    pub fn set_verification_commands(&self, commands: Vec<String>) {
        *self.verification_commands.lock().expect("commands lock") = commands;
    }

    pub fn record_changed_paths(&self, paths: Vec<String>) {
        *self.changed_paths.lock().expect("changed paths lock") = paths;
    }

    /// Advances the authoritative policy revision so the next model turn fails closed cleanly.
    pub fn bump_expected_policy_revision(&self, new_policy_revision: u32) {
        self.expected_policy_revision
            .store(new_policy_revision, Ordering::SeqCst);
    }

    pub fn bump_expected_ticket_revision(&self, new_ticket_revision: Option<u32>) {
        *self
            .expected_ticket_revision
            .lock()
            .expect("ticket rev lock") = new_ticket_revision;
    }

    pub fn latest_checkpoint(&self) -> Option<CompactionCheckpoint> {
        self.checkpoint.lock().expect("checkpoint lock").clone()
    }

    pub fn telemetry_snapshot(&self) -> ToolUsageTelemetry {
        self.telemetry.lock().expect("telemetry lock").clone()
    }

    pub fn current_active_tools(&self) -> Vec<String> {
        let loadout = self.loadout.lock().expect("loadout lock");
        collect_active_names(&self.control_tools, &loadout)
    }
}

impl RuntimeGatewayHooks for LiveRuntimeHooks {
    fn session_metadata(&self) -> &RuntimeSessionMetadata {
        &self.session_meta
    }

    fn extra_tools(&self) -> Vec<BridgeToolDescriptor> {
        self.control_tools.clone()
    }

    fn inactive_initial_tools(&self) -> BTreeSet<String> {
        let loadout = self.loadout.lock().expect("loadout lock");
        loadout
            .deferred_tools
            .iter()
            .map(|t| t.name.clone())
            .collect()
    }

    fn prepare_context(
        &self,
        phase: &str,
        active_tools: &[String],
        _prompt: Option<&str>,
        messages: Option<&[Value]>,
    ) -> Result<Value> {
        let manifest = self.manifest.lock().expect("manifest lock").clone();
        let expected_policy = self.expected_policy_revision.load(Ordering::SeqCst);
        let expected_ticket = *self
            .expected_ticket_revision
            .lock()
            .expect("ticket rev lock");
        manifest.validate_revisions(expected_policy, expected_ticket)?;

        let checkpoint = self.checkpoint.lock().expect("checkpoint lock").clone();

        if phase == "before_agent_start" {
            let mut block = manifest.render_prompt_block();
            if let Some(ref cp) = checkpoint {
                block.push('\n');
                block.push_str(&cp.render_checkpoint_summary());
            }
            let sanitized = self.redactor.redact_str(&block);
            return Ok(json!({
                "customMessage": {
                    "customType": "ohmyfave-task-manifest",
                    "content": sanitized,
                    "display": false,
                    "details": {
                        "prefixDigest": manifest.prefix_digest,
                        "policyRevision": manifest.policy_revision,
                        "ticketRevision": manifest.ticket_revision,
                        "activeToolsCount": active_tools.len(),
                    }
                }
            }));
        }

        if let (Some(cp), Some(msgs)) = (checkpoint, messages) {
            let rehydrated = rehydrate_messages_with_checkpoint(&cp, msgs);
            return Ok(json!({ "messages": rehydrated }));
        }

        Ok(json!({}))
    }

    fn search_tools(&self, query: &str, capability_tags: &[String]) -> Result<Value> {
        let q = query.trim().to_ascii_lowercase();
        let tags_lower: Vec<String> = capability_tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let loadout = self.loadout.lock().expect("loadout lock");
        let mut matches = Vec::new();
        for (active, tool) in loadout
            .direct_tools
            .iter()
            .map(|t| (true, t))
            .chain(loadout.deferred_tools.iter().map(|t| (false, t)))
        {
            let text_match = q.is_empty()
                || tool.name.to_ascii_lowercase().contains(&q)
                || tool.description.to_ascii_lowercase().contains(&q)
                || tool.server_id.to_ascii_lowercase().contains(&q)
                || tool
                    .tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(&q));
            let tag_match = tags_lower.is_empty()
                || tags_lower.iter().any(|needle| {
                    tool.tags
                        .iter()
                        .any(|tag| tag.to_ascii_lowercase().contains(needle))
                });
            if text_match && tag_match {
                matches.push(json!({
                    "name": tool.name,
                    "serverId": tool.server_id,
                    "description": tool.description,
                    "estimatedSchemaTokens": tool.estimated_schema_tokens(),
                    "active": active,
                    "tags": tool.tags,
                }));
            }
        }

        self.telemetry.lock().expect("telemetry lock").tool_searches += 1;

        Ok(json!({
            "role": self.role,
            "query": query,
            "matches": matches,
            "deferredCount": loadout.deferred_tools.len(),
            "activeCount": loadout.direct_tools.len() + self.control_tools.len(),
        }))
    }

    fn activate_tools(&self, tool_ids: &[String]) -> Result<Vec<String>> {
        if tool_ids.is_empty() {
            return Err(HarnessError::Validation(
                "activate_tools requires at least one toolId".into(),
            ));
        }

        let mut loadout = self.loadout.lock().expect("loadout lock");
        let control_names: BTreeSet<&str> =
            self.control_tools.iter().map(|t| t.name.as_str()).collect();

        // Fail closed before mutating if any requested tool is unknown or denied for this role.
        for id in tool_ids {
            if control_names.contains(id.as_str()) {
                continue;
            }
            let eligible = loadout.direct_tools.iter().any(|t| t.name == *id)
                || loadout.deferred_tools.iter().any(|t| t.name == *id);
            if !eligible {
                return Err(HarnessError::PolicyDenied(format!(
                    "tool '{id}' is denied or unknown for role {}",
                    self.role
                )));
            }
        }

        let mut records = Vec::new();
        for id in tool_ids {
            if control_names.contains(id.as_str()) {
                continue;
            }
            let already_active = loadout.direct_tools.iter().any(|t| t.name == *id);
            loadout.activate(id)?;
            if !already_active {
                let server_id = loadout
                    .direct_tools
                    .iter()
                    .find(|t| t.name == *id)
                    .map(|t| t.server_id.clone())
                    .unwrap_or_else(|| "unknown".into());
                records.push(ToolActivationRecord {
                    tool_name: id.clone(),
                    server_id,
                    role: self.role,
                    reason: "explicit_model_activation".into(),
                    activated_at_utc: Utc::now(),
                });
            }
        }

        let direct_tokens = loadout.direct_estimated_tokens;
        let active_names = collect_active_names(&self.control_tools, &loadout);
        drop(loadout);

        let mut tel = self.telemetry.lock().expect("telemetry lock");
        tel.tool_activations += records.len() as u64;
        tel.direct_estimated_tokens = direct_tokens;
        tel.activation_history.extend(records);

        Ok(active_names)
    }

    fn search_skills(&self, query: &str) -> Result<Value> {
        let q = query.trim().to_ascii_lowercase();
        let selection = self.skill_registry.select_descriptions(
            self.role,
            &self.profile,
            &[],
            DEFAULT_SKILL_SEARCH_BUDGET_TOKENS,
        );
        let filtered: Vec<_> = selection
            .selected
            .into_iter()
            .filter(|s| {
                q.is_empty()
                    || s.name.to_ascii_lowercase().contains(&q)
                    || s.description.to_ascii_lowercase().contains(&q)
                    || s.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
            })
            .collect();

        self.telemetry
            .lock()
            .expect("telemetry lock")
            .skill_searches += 1;

        Ok(json!({
            "role": self.role,
            "query": query,
            "estimator": selection.estimator,
            "budgetTokens": selection.budget_tokens,
            "skills": filtered,
        }))
    }

    fn load_skill(&self, name: &str) -> Result<Value> {
        let body = self
            .skill_registry
            .load_skill_body(self.role, &self.profile, name)?;
        let sanitized = self.redactor.redact_str(body);

        let mut tel = self.telemetry.lock().expect("telemetry lock");
        tel.skill_loads += 1;
        if !tel.loaded_skills.iter().any(|s| s == name) {
            tel.loaded_skills.push(name.to_string());
        }

        Ok(json!({
            "name": name,
            "role": self.role,
            "content": sanitized,
        }))
    }

    fn build_compaction(
        &self,
        first_kept_entry_id: Option<&str>,
        tokens_before: Option<u64>,
    ) -> Result<Value> {
        let manifest = self.manifest.lock().expect("manifest lock").clone();
        let expected_policy = self.expected_policy_revision.load(Ordering::SeqCst);
        let expected_ticket = *self
            .expected_ticket_revision
            .lock()
            .expect("ticket rev lock");
        manifest.validate_revisions(expected_policy, expected_ticket)?;

        let changed_paths = self
            .changed_paths
            .lock()
            .expect("changed paths lock")
            .clone();
        let verification_commands = self
            .verification_commands
            .lock()
            .expect("commands lock")
            .clone();

        let cp = CompactionCheckpoint::from_manifest(
            &manifest,
            changed_paths,
            verification_commands,
            vec!["Compaction triggered under supervised OhMyFAVE session".into()],
        )
        .with_compaction_bounds(first_kept_entry_id.map(ToOwned::to_owned), tokens_before);

        let result = cp.to_pi_compaction_result();
        *self.checkpoint.lock().expect("checkpoint lock") = Some(cp);
        self.telemetry
            .lock()
            .expect("telemetry lock")
            .compaction_checkpoints += 1;

        Ok(result)
    }
}

fn collect_active_names(
    control_tools: &[BridgeToolDescriptor],
    loadout: &RoleToolLoadout,
) -> Vec<String> {
    let mut names: BTreeSet<String> = control_tools.iter().map(|t| t.name.clone()).collect();
    for tool in &loadout.direct_tools {
        names.insert(tool.name.clone());
    }
    names.into_iter().collect()
}

fn default_control_tool_descriptors() -> Vec<BridgeToolDescriptor> {
    vec![
        BridgeToolDescriptor {
            server_id: "harness-control".into(),
            name: "search_tools".into(),
            description: "Search role-eligible MCP tools by keyword or capability tag without loading full schemas.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "capabilityTags": { "type": "array", "items": { "type": "string" } }
                }
            }),
            active: true,
        },
        BridgeToolDescriptor {
            server_id: "harness-control".into(),
            name: "activate_tools".into(),
            description: "Activate authorized deferred tool IDs for the next LLM inference turn.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["toolIds"],
                "properties": {
                    "toolIds": { "type": "array", "items": { "type": "string" } }
                }
            }),
            active: true,
        },
        BridgeToolDescriptor {
            server_id: "harness-control".into(),
            name: "search_skills".into(),
            description: "Search role-compatible skill metadata within budget.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                }
            }),
            active: true,
        },
        BridgeToolDescriptor {
            server_id: "harness-control".into(),
            name: "load_skill".into(),
            description: "Load authorized full instructions for an eligible skill name.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" }
                }
            }),
            active: true,
        },
    ]
}
