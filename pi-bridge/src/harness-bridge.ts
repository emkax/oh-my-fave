// Minimal thin Pi 0.85.1 extension bridging authorized tools to the Rust control plane.
// Security decisions are enforced in Rust; this extension contains zero policy or scheduler logic.

interface ToolDescriptor {
  serverId: string;
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
  active: boolean;
}

interface ToolsResponse {
  tools: ToolDescriptor[];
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

interface PiHeaderTheme {
  fg(color: "accent" | "muted" | "text", text: string): string;
  bold(text: string): string;
}

interface PiHeader {
  render(width: number): string[];
  invalidate(): void;
}

interface PiSessionStartContext {
  mode: "tui" | "rpc" | "json" | "print";
  ui: {
    setHeader(factory: (tui: unknown, theme: PiHeaderTheme) => PiHeader): void;
    setStatus(key: string, text: string | undefined): void;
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
      ctx: unknown
    ) => Promise<{ block: true; reason: string; terminate?: boolean } | void> | void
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
}

function showOhMyFaveHeader(ui: PiSessionStartContext["ui"]): void {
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

      return [
        "",
        accent("╭──────╮"),
        `${accent("│ ▛▀▀  │")}  ${name("OhMyFAVE")}`,
        `${accent("│ ▙━✦  │")}  ${muted(scope)}`,
        `${accent("│ ▌    │")}  ${hint("Enter", "Send")}    ${hint("/model", "Choose model")}`,
        `${accent("╰──────╯")}  ${hint("/", "Commands")}    ${hint("/quit", "Back to launcher")}`,
        "",
      ];
    },
    invalidate() {},
  }));
  ui.setStatus("ohmyfave", "✦ OhMyFAVE");
}

export default function harnessBridge(pi: PiExtensionAPI): void {
  const gatewayUrl = process.env.HARNESS_GATEWAY_URL;
  const sessionToken = process.env.HARNESS_SESSION_TOKEN;

  if (!gatewayUrl || !sessionToken) {
    throw new Error(
      "harness-bridge requires HARNESS_GATEWAY_URL and HARNESS_SESSION_TOKEN"
    );
  }

  const authorizedTools = new Map<string, ToolDescriptor>();

  // Defense-in-depth: block any tool not explicitly granted by the Rust gateway.
  pi.on("tool_call", async (event) => {
    if (!authorizedTools.has(event.toolName)) {
      return {
        block: true,
        reason: `Tool '${event.toolName}' is not in the authorized gateway inventory`,
        terminate: true,
      };
    }
  });

  pi.on("session_start", async (_event, ctx) => {
    if (ctx.mode === "tui") {
      showOhMyFaveHeader(ctx.ui);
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
    const activeNames: string[] = [];

    for (const tool of payload.tools) {
      authorizedTools.set(tool.name, tool);
      if (tool.active) {
        activeNames.push(tool.name);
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
          if (!invokeRes.ok) {
            return {
              content: [{ type: "text", text: `Gateway denied/error: ${bodyText}` }],
              details: { status: invokeRes.status },
              isError: true,
            };
          }
          return {
            content: [{ type: "text", text: bodyText }],
            details: { serverId: tool.serverId },
          };
        },
      });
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
