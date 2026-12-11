// Thin scoped Pi 0.85.1 extension bridging authorized tools, context injection,
// capability activation, compaction checkpoints, native workflow slash commands, and fail-closed safety hooks to Rust.
// Security decisions and workflow orchestration live in Rust; this extension contains zero policy or scheduler logic.

import * as crypto from "node:crypto";
import * as fs from "node:fs";

interface ToolDescriptor {
  serverId: string;
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
  active: boolean;
}

interface ToolsResponse {
  tools: ToolDescriptor[];
  runtimeEnabled?: boolean;
  workflowsEnabled?: boolean;
}

interface PiToolInfo {
  name: string;
  sourceInfo?: {
    source?: string;
    path?: string;
  };
}

interface PiToolCallEvent {
  toolName: string;
  toolCallId: string;
  input: Record<string, unknown>;
}

interface PiToolResultEvent {
  toolName: string;
  toolCallId: string;
  content: Array<{ type: string; text?: string }>;
  details?: unknown;
  isError?: boolean;
}

interface PiHeaderTheme {
  fg(color: "accent" | "muted" | "text", text: string): string;
  bold(text: string): string;
}

interface PiHeader {
  render(width: number): string[];
  invalidate(): void;
}

interface WorkflowCatalogItem {
  id: string;
  wf_id: string;
  command: string;
  resolved_command: string;
  resolved_aliases?: string[];
  priority: string;
  mutation_class: string;
  available_for_role: boolean;
  argument_hint: string;
  summary: string;
  stages?: string[];
  required_artifacts?: string[];
}

interface WorkflowCatalogPayload {
  workflows?: WorkflowCatalogItem[];
}

interface PiSessionStartContext {
  mode: "tui" | "rpc" | "json" | "print";
  abort?: () => void;
  ui: {
    setHeader(factory: (tui: unknown, theme: PiHeaderTheme) => PiHeader): void;
    setStatus(key: string, text: string | undefined): void;
    setWidget?(key: string, content: string[] | undefined): void;
    notify?(message: string, level?: string): void;
    select?(title: string, options: string[]): Promise<string | undefined>;
    setEditorText?(text: string): void;
  };
}

interface PiRuntimeContext {
  mode?: "tui" | "rpc" | "json" | "print";
  abort?: () => void;
  ui?: {
    setStatus?(key: string, text: string | undefined): void;
    setWidget?(key: string, content: string[] | undefined): void;
    notify?(message: string, level?: string): void;
    select?(title: string, options: string[]): Promise<string | undefined>;
    setEditorText?(text: string): void;
  };
}

interface PiExtensionAPI {
  on(
    event: "session_start",
    handler: (event: unknown, ctx: PiSessionStartContext) => Promise<void> | void
  ): void;
  on(
    event: "tool_call",
    handler: (
      event: PiToolCallEvent,
      ctx: PiRuntimeContext
    ) => Promise<{ block: true; reason: string; terminate?: boolean } | void> | void
  ): void;
  on(
    event: "tool_result",
    handler: (
      event: PiToolResultEvent,
      ctx: PiRuntimeContext
    ) => Promise<{ content?: Array<{ type: string; text?: string }> } | void> | void
  ): void;
  on(
    event: "user_bash",
    handler: (
      event: { command: string },
      ctx: PiRuntimeContext
    ) => Promise<{
      result: { output: string; exitCode: number; cancelled: boolean; truncated: boolean };
    }>
  ): void;
  on(
    event: "before_agent_start",
    handler: (
      event: { prompt: string; systemPrompt: string },
      ctx: PiRuntimeContext
    ) => Promise<{ systemPrompt?: string; message?: unknown } | void>
  ): void;
  on(
    event: "context",
    handler: (
      event: { messages: unknown[] },
      ctx: PiRuntimeContext
    ) => Promise<{ messages?: unknown[] } | void>
  ): void;
  on(
    event: "session_before_compact",
    handler: (
      event: { preparation?: Record<string, unknown> },
      ctx: PiRuntimeContext
    ) => Promise<{ cancel?: boolean; compaction?: unknown } | void>
  ): void;
  registerTool(definition: {
    name: string;
    label: string;
    description: string;
    parameters: Record<string, unknown>;
    execute: (
      toolCallId: string,
      params: Record<string, unknown>,
      signal: AbortSignal | undefined,
      onUpdate: unknown,
      ctx: unknown
    ) => Promise<{
      content: Array<{ type: "text"; text: string }>;
      details: Record<string, unknown>;
      isError?: boolean;
    }>;
  }): void;
  getActiveTools(): string[];
  getAllTools(): PiToolInfo[];
  setActiveTools(names: string[]): void;
  registerCommand?(
    name: string,
    options: {
      description?: string;
      getArgumentCompletions?: (
        argumentPrefix: string
      ) => Promise<Array<{ value: string; label: string; description?: string }> | null>;
      handler: (args: string, ctx: PiRuntimeContext) => Promise<void>;
    }
  ): void;
  sendMessage?(
    message: {
      customType: string;
      content: string;
      display: boolean;
      details?: unknown;
    },
    options?: { triggerTurn?: boolean; deliverAs?: "steer" | "followUp" | "nextTurn" }
  ): void;
}

const MAX_TOOL_OUTPUT_BYTES = 64 * 1024;
const CONTROL_TOOLS = new Set(["search_tools", "activate_tools", "search_skills", "load_skill"]);

function sanitizeBoundedText(input: string): { text: string; redacted: boolean; truncated: boolean } {
  let redacted = false;
  let out = input.replace(
    /\b(ghp_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{20,}|Bearer\s+[A-Za-z0-9._-]{12,})\b/g,
    () => {
      redacted = true;
      return "[REDACTED]";
    }
  );
  let truncated = false;
  const buf = Buffer.from(out, "utf8");
  if (buf.length > MAX_TOOL_OUTPUT_BYTES) {
    out = `${buf.subarray(0, MAX_TOOL_OUTPUT_BYTES).toString("utf8")}\n... [TRUNCATED]`;
    truncated = true;
  }
  return { text: out, redacted, truncated };
}

function showOhMyFaveHeader(
  ui: PiSessionStartContext["ui"],
  workflowCatalog: WorkflowCatalogItem[] = []
): void {
  const role = process.env.HARNESS_INTERACTIVE_ROLE ?? "";
  const scope = /^[a-z-]{1,24}$/.test(role) ? `${role} · Tool preview` : "Tool preview";

  ui.setHeader((_tui, theme) => ({
    render(width) {
      const accent = (text: string) => theme.fg("accent", text);
      const muted = (text: string) => theme.fg("muted", text);
      const hint = (key: string, action: string) => `${accent(key)}  ${muted(action)}`;
      const name = (text: string) => theme.bold(theme.fg("text", text));

      if (width < 56) {
        const mark = width >= 14 ? "▙━✦  " : "";
        return [
          "",
          accent(mark) + name("OhMyFAVE".slice(0, width - mark.length)),
          muted(scope.slice(0, width)),
          ...[
            ["Enter", "Send"],
            ["/model", "Choose model"],
            ["/", "Commands"],
            ["/quit", "Back to launcher"],
          ]
            .filter(([key, action]) => key.length + 2 + action.length <= width)
            .map(([key, action]) => hint(key, action)),
          "",
        ];
      }

      const baseLines = [
        "",
        accent("╭──────╮"),
        `${accent("│ ▛▀▀  │")}  ${name("OhMyFAVE")}`,
        `${accent("│ ▙━✦  │")}  ${muted(scope)}`,
        `${accent("│ ▌    │")}  ${hint("Enter", "Send")}    ${hint("/model", "Choose model")}`,
        `${accent("╰──────╯")}  ${hint("/", "Commands")}    ${hint("/quit", "Back to launcher")}`,
        "",
      ];

      if (workflowCatalog.length > 0 && width >= 78) {
        const p0 = workflowCatalog
          .filter((w) => w.priority === "P0")
          .slice(0, 5)
          .map((w) => `/${w.resolved_command}${w.available_for_role ? "" : " (locked)"}`);
        baseLines.splice(
          baseLines.length - 1,
          0,
          `${accent("Engineering Workflows:")} ${muted(p0.join("  "))}  ${hint("/workflows", "Browse all")}`
        );
      }

      return baseLines;
    },
    invalidate() {},
  }));
  ui.setStatus("ohmyfave", "✦ OhMyFAVE");
}

export default function harnessBridge(pi: PiExtensionAPI): void {
  const gatewayUrl = process.env.HARNESS_GATEWAY_URL;
  const sessionToken = process.env.HARNESS_SESSION_TOKEN;

  if (!gatewayUrl || !sessionToken) {
    throw new Error("harness-bridge requires HARNESS_GATEWAY_URL and HARNESS_SESSION_TOKEN");
  }

  const authorizedTools = new Map<string, ToolDescriptor>();
  const registeredCommands = new Set<string>();
  let workflowCatalog: WorkflowCatalogItem[] = [];
  let runtimeEnabled = false;

  async function getGateway(
    path: string,
    signal?: AbortSignal
  ): Promise<{ ok: boolean; status: number; json: any; text: string }> {
    const res = await fetch(`${gatewayUrl}${path}`, {
      method: "GET",
      headers: {
        Authorization: `Bearer ${sessionToken}`,
      },
      signal,
    });
    const text = await res.text();
    let parsed: any = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
    return { ok: res.ok, status: res.status, json: parsed, text };
  }

  function renderWorkflowReceipt(ctx: PiRuntimeContext, title: string, data: any, isOk: boolean): void {
    const cleanText = sanitizeBoundedText(
      typeof data === "string" ? data : JSON.stringify(data, null, 2)
    ).text;
    const shortLine = data?.run_id
      ? `${data.resolved_command ?? title} [${data.run_id}] state=${data.state ?? "unknown"} verdict=${data.verdict ?? "-"}`
      : `${title}: ${cleanText.slice(0, 120)}`;
    if (ctx.mode === "tui") {
      ctx.ui?.setStatus?.("ohmyfave", `✦ ${shortLine}`);
      ctx.ui?.setWidget?.("ohmyfave-workflow", shortLine.split("\n"));
    }
    ctx.ui?.notify?.(shortLine, isOk ? "info" : "warning");
    pi.sendMessage?.(
      {
        customType: "ohmyfave-workflow-receipt",
        content: `[OhMyFAVE Workflow Receipt] ${shortLine}\n\n${cleanText}`,
        display: true,
        details: data,
      },
      { triggerTurn: false }
    );
  }

  function registerWorkflowCommands(items: WorkflowCatalogItem[]): void {
    if (typeof pi.registerCommand !== "function" || items.length === 0) {
      return;
    }

    const fetchCompletions = async (cmdName: string, argumentPrefix: string) => {
      try {
        const resp = await getGateway(
          `/workflows/completions?command=${encodeURIComponent(cmdName)}&prefix=${encodeURIComponent(argumentPrefix)}`
        );
        if (!resp.ok || !Array.isArray(resp.json?.items)) {
          return null;
        }
        return resp.json.items.map((entry: any) => ({
          value: String(entry.value ?? entry),
          label: String(entry.label ?? entry.value ?? entry),
          description: entry.description ? String(entry.description) : undefined,
        }));
      } catch {
        return null;
      }
    };

    for (const item of items) {
      const names = [item.resolved_command, ...(item.resolved_aliases ?? [])];
      for (const cmdName of names) {
        if (registeredCommands.has(cmdName)) {
          continue;
        }
        registeredCommands.add(cmdName);
        const lockNote = item.available_for_role ? "" : " [role-restricted]";
        pi.registerCommand(cmdName, {
          description: `[${item.wf_id}] ${item.summary}${item.argument_hint ? ` (${item.argument_hint})` : ""}${lockNote}`,
          getArgumentCompletions: (prefix) => fetchCompletions(item.resolved_command, prefix),
          handler: async (args, ctx) => {
            const requestId = crypto.randomUUID();
            const resp = await postGateway("/workflows/run", {
              command: item.resolved_command,
              args: args ?? "",
              requestId,
            });
            renderWorkflowReceipt(
              ctx,
              `/${cmdName}`,
              resp.json ?? resp.text,
              resp.ok
            );
          },
        });
      }
    }

    if (!registeredCommands.has("workflows")) {
      registeredCommands.add("workflows");
      pi.registerCommand("workflows", {
        description: "Browse OhMyFAVE bundled engineering workflows and prefill editor without auto-executing",
        handler: async (args, ctx) => {
          const q = (args ?? "").trim().toLowerCase();
          const filtered = workflowCatalog.filter(
            (w) =>
              !q ||
              w.resolved_command.toLowerCase().includes(q) ||
              w.summary.toLowerCase().includes(q) ||
              w.wf_id.toLowerCase().includes(q)
          );
          if (ctx.mode === "tui" && ctx.ui?.select && ctx.ui?.setEditorText) {
            const options = filtered.map(
              (w) =>
                `/${w.resolved_command} ${w.argument_hint} — ${w.summary} [${w.mutation_class}${w.available_for_role ? "" : ", locked"}]`
            );
            const picked = await ctx.ui.select("Engineering Workflows (prefills editor)", options);
            if (picked) {
              const cmd = picked.split(" ")[0];
              ctx.ui.setEditorText(`${cmd} `);
            }
            return;
          }
          renderWorkflowReceipt(ctx, "/workflows", { count: filtered.length, workflows: filtered }, true);
        },
      });
    }

    if (!registeredCommands.has("workflow-status")) {
      registeredCommands.add("workflow-status");
      pi.registerCommand("workflow-status", {
        description: "Inspect persisted OhMyFAVE workflow run state and evidence",
        getArgumentCompletions: (prefix) => fetchCompletions("workflow-status", prefix),
        handler: async (args, ctx) => {
          const rid = (args ?? "").trim();
          const path = rid ? `/workflows/status?run_id=${encodeURIComponent(rid)}` : "/workflows/status";
          const resp = await getGateway(path);
          renderWorkflowReceipt(ctx, "/workflow-status", resp.json ?? resp.text, resp.ok);
        },
      });
    }

    if (!registeredCommands.has("workflow-resume")) {
      registeredCommands.add("workflow-resume");
      pi.registerCommand("workflow-resume", {
        description: "Re-verify workspace revision and resume an interrupted or paused workflow run",
        getArgumentCompletions: (prefix) => fetchCompletions("workflow-resume", prefix),
        handler: async (args, ctx) => {
          const resp = await postGateway("/workflows/resume", { runId: (args ?? "").trim() });
          renderWorkflowReceipt(ctx, "/workflow-resume", resp.json ?? resp.text, resp.ok);
        },
      });
    }

    if (!registeredCommands.has("workflow-cancel")) {
      registeredCommands.add("workflow-cancel");
      pi.registerCommand("workflow-cancel", {
        description: "Cancel an active OhMyFAVE workflow run cleanly",
        getArgumentCompletions: (prefix) => fetchCompletions("workflow-cancel", prefix),
        handler: async (args, ctx) => {
          const resp = await postGateway("/workflows/cancel", {
            runId: (args ?? "").trim(),
            reason: "operator_slash_cancel",
          });
          renderWorkflowReceipt(ctx, "/workflow-cancel", resp.json ?? resp.text, resp.ok);
        },
      });
    }
  }

  const catalogPath = process.env.HARNESS_WORKFLOW_CATALOG_PATH;
  if (catalogPath && fs.existsSync(catalogPath)) {
    try {
      const parsed = JSON.parse(fs.readFileSync(catalogPath, "utf8")) as WorkflowCatalogPayload;
      if (Array.isArray(parsed.workflows)) {
        workflowCatalog = parsed.workflows;
        registerWorkflowCommands(workflowCatalog);
      }
    } catch {
      // Ignore malformed preloaded file; session_start fetches authoritative gateway catalog.
    }
  }

  async function postGateway(
    path: string,
    body: Record<string, unknown>,
    signal?: AbortSignal
  ): Promise<{ ok: boolean; status: number; json: any; text: string }> {
    const res = await fetch(`${gatewayUrl}${path}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${sessionToken}`,
      },
      body: JSON.stringify(body),
      signal,
    });
    const text = await res.text();
    let parsed: any = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
    return { ok: res.ok, status: res.status, json: parsed, text };
  }

  // Defense-in-depth: fail closed if any tool outside authorized gateway inventory is called,
  // or if hook inspection itself throws.
  pi.on("tool_call", async (event) => {
    try {
      if (!authorizedTools.has(event.toolName)) {
        return {
          block: true,
          reason: `Tool '${event.toolName}' is not in the authorized gateway inventory`,
          terminate: true,
        };
      }
      if (runtimeEnabled && !pi.getActiveTools().includes(event.toolName)) {
        return {
          block: true,
          reason: `Tool '${event.toolName}' is not currently activated; activate authorized tools explicitly`,
        };
      }
    } catch (err) {
      return {
        block: true,
        reason: `Fail-closed tool_call hook error: ${err instanceof Error ? err.message : String(err)}`,
        terminate: true,
      };
    }
  });

  // Block raw ! / !! bash escapes in interactive Pi sessions cleanly.
  pi.on("user_bash", async () => ({
    result: {
      output: "PolicyDenied: direct bash/powershell execution disabled by OhMyFAVE",
      exitCode: 126,
      cancelled: false,
      truncated: false,
    },
  }));

  // Enforce bounded tool outputs and secret redaction before text re-enters LLM context.
  pi.on("tool_result", async (event) => {
    let changed = false;
    const content = event.content.map((part) => {
      if (part.type === "text" && typeof part.text === "string") {
        const sanitized = sanitizeBoundedText(part.text);
        if (sanitized.redacted || sanitized.truncated) {
          changed = true;
          return { ...part, text: sanitized.text };
        }
      }
      return part;
    });
    return changed ? { content } : undefined;
  });

  pi.on("before_agent_start", async (event, ctx) => {
    if (!runtimeEnabled) {
      return;
    }
    try {
      const resp = await postGateway("/context", {
        phase: "before_agent_start",
        prompt: event.prompt,
        activeTools: pi.getActiveTools(),
      });
      if (!resp.ok) {
        ctx.abort?.();
        throw new Error(`Gateway rejected before_agent_start context (${resp.status}): ${resp.text}`);
      }
      if (resp.json?.systemPrompt || resp.json?.customMessage) {
        return {
          systemPrompt: resp.json.systemPrompt,
          message: resp.json.customMessage,
        };
      }
    } catch (err) {
      ctx.abort?.();
      throw err;
    }
  });

  // Upstream runner.js emitContext catches errors and continues with unmodified messages!
  // We explicitly call ctx.abort() on any gateway/policy rejection so it NEVER fails open.
  pi.on("context", async (event, ctx) => {
    if (!runtimeEnabled) {
      return;
    }
    try {
      const resp = await postGateway("/context", {
        phase: "context",
        activeTools: pi.getActiveTools(),
        messages: event.messages,
      });
      if (!resp.ok) {
        ctx.abort?.();
        return;
      }
      if (Array.isArray(resp.json?.messages)) {
        return { messages: resp.json.messages };
      }
    } catch {
      ctx.abort?.();
    }
  });

  pi.on("session_before_compact", async (event, ctx) => {
    if (!runtimeEnabled) {
      return;
    }
    try {
      const prep = event.preparation ?? {};
      const resp = await postGateway("/compaction/checkpoint", {
        firstKeptEntryId: prep.firstKeptEntryId,
        tokensBefore: prep.tokensBefore,
        fileOps: prep.fileOps,
      });
      if (!resp.ok) {
        ctx.abort?.();
        return { cancel: true };
      }
      if (resp.json?.compaction) {
        return { compaction: resp.json.compaction };
      }
    } catch {
      ctx.abort?.();
      return { cancel: true };
    }
  });

  function registerControlTools(): void {
    const specs: Array<{ name: string; path: string; description: string; params: Record<string, unknown> }> = [
      {
        name: "search_tools",
        path: "/tools/search",
        description: "Search role-eligible MCP tools by keyword or capability tag without loading full schemas.",
        params: {
          type: "object",
          properties: {
            query: { type: "string" },
            capabilityTags: { type: "array", items: { type: "string" } },
          },
        },
      },
      {
        name: "activate_tools",
        path: "/tools/activate",
        description: "Activate authorized deferred tool IDs for the next LLM inference turn.",
        params: {
          type: "object",
          required: ["toolIds"],
          properties: {
            toolIds: { type: "array", items: { type: "string" } },
          },
        },
      },
      {
        name: "search_skills",
        path: "/skills/search",
        description: "Search role-compatible skill metadata within budget.",
        params: {
          type: "object",
          properties: {
            query: { type: "string" },
          },
        },
      },
      {
        name: "load_skill",
        path: "/skills/load",
        description: "Load authorized full instructions for an eligible skill name.",
        params: {
          type: "object",
          required: ["name"],
          properties: {
            name: { type: "string" },
          },
        },
      },
    ];

    for (const spec of specs) {
      pi.registerTool({
        name: spec.name,
        label: spec.name,
        description: spec.description,
        parameters: spec.params,
        async execute(_toolCallId, params, signal) {
          const resp = await postGateway(spec.path, params ?? {}, signal);
          if (!resp.ok) {
            return {
              content: [{ type: "text", text: `Gateway denied: ${resp.text}` }],
              details: { status: resp.status },
              isError: true,
            };
          }
          if (spec.name === "activate_tools" && Array.isArray(resp.json?.activeTools)) {
            pi.setActiveTools(resp.json.activeTools);
          }
          const sanitized = sanitizeBoundedText(resp.text);
          return {
            content: [{ type: "text", text: sanitized.text }],
            details: { activeTools: pi.getActiveTools() },
          };
        },
      });
    }
  }

  pi.on("session_start", async (_event, ctx) => {
    if (ctx.mode === "tui") {
      showOhMyFaveHeader(ctx.ui, workflowCatalog);
    }

    const res = await fetch(`${gatewayUrl}/tools`, {
      method: "GET",
      headers: {
        Authorization: `Bearer ${sessionToken}`,
      },
    });
    if (!res.ok) {
      throw new Error(`Failed to fetch gateway tools: HTTP ${res.status}`);
    }
    const payload = (await res.json()) as ToolsResponse;
    runtimeEnabled = Boolean(payload.runtimeEnabled);

    if (payload.workflowsEnabled && workflowCatalog.length === 0) {
      try {
        const wfRes = await getGateway("/workflows/catalog");
        if (wfRes.ok && Array.isArray(wfRes.json?.workflows)) {
          workflowCatalog = wfRes.json.workflows as WorkflowCatalogItem[];
          registerWorkflowCommands(workflowCatalog);
          if (ctx.mode === "tui") {
            showOhMyFaveHeader(ctx.ui, workflowCatalog);
          }
        }
      } catch {
        // Ignore transient catalog lookup failures without crashing session_start.
      }
    }
    const activeNames: string[] = [];

    for (const tool of payload.tools) {
      authorizedTools.set(tool.name, tool);
      if (tool.active) {
        activeNames.push(tool.name);
      }
      if (CONTROL_TOOLS.has(tool.name)) {
        continue;
      }

      pi.registerTool({
        name: tool.name,
        label: tool.name,
        description: tool.description,
        parameters: tool.inputSchema,
        async execute(_toolCallId, params, signal) {
          const invokeRes = await fetch(`${gatewayUrl}/invoke`, {
            method: "POST",
            headers: {
              "Content-Type": "application/json",
              Authorization: `Bearer ${sessionToken}`,
            },
            body: JSON.stringify({
              serverId: tool.serverId,
              toolName: tool.name,
              arguments: params ?? {},
            }),
            signal,
          });
          const bodyText = await invokeRes.text();
          const sanitized = sanitizeBoundedText(bodyText);
          if (!invokeRes.ok) {
            return {
              content: [{ type: "text", text: `Gateway denied/error: ${sanitized.text}` }],
              details: { status: invokeRes.status },
              isError: true,
            };
          }
          return {
            content: [{ type: "text", text: sanitized.text }],
            details: { serverId: tool.serverId, truncated: sanitized.truncated },
          };
        },
      });
    }

    if (runtimeEnabled) {
      registerControlTools();
    }

    pi.setActiveTools(activeNames);

    const reportedActive = pi.getActiveTools();
    const reportedAll = pi.getAllTools().map((t) => ({
      name: t.name,
      source: t.sourceInfo?.source ?? "unknown",
    }));

    const invRes = await fetch(`${gatewayUrl}/inventory`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${sessionToken}`,
      },
      body: JSON.stringify({
        activeTools: reportedActive,
        allTools: reportedAll,
      }),
    });
    if (!invRes.ok) {
      throw new Error(`Gateway rejected tool inventory handshake: HTTP ${invRes.status}`);
    }
  });
}
