// TEST-ONLY deterministic provider fixture for real Pi 0.85.1 integration tests.
// Never load this extension in production harness launches.
import * as fs from "node:fs";
import * as path from "node:path";
import { createAssistantMessageEventStream } from "@earendil-works/pi-ai";

interface ToolSpecLike {
  name: string;
  description?: string;
}

interface ContextLike {
  systemPrompt?: string;
  messages?: Array<{
    role?: string;
    customType?: string;
    content?: unknown;
  }>;
  tools?: ToolSpecLike[];
}

function appendTraceLog(entry: Record<string, unknown>): void {
  const logPath = process.env.HARNESS_FAKE_PROVIDER_LOG;
  if (!logPath) {
    return;
  }
  fs.mkdirSync(path.dirname(logPath), { recursive: true });
  fs.appendFileSync(logPath, `${JSON.stringify(entry)}\n`, "utf8");
}

function extractUserText(context: ContextLike): string {
  const msgs = context.messages ?? [];
  for (let i = msgs.length - 1; i >= 0; i--) {
    const m = msgs[i];
    if (m?.role === "user") {
      if (typeof m.content === "string") {
        return m.content;
      }
      if (Array.isArray(m.content)) {
        return m.content
          .map((p: { text?: string }) => (typeof p?.text === "string" ? p.text : ""))
          .join("\n");
      }
    }
  }
  return "";
}

function countToolResults(context: ContextLike): number {
  return (context.messages ?? []).filter((m) => m?.role === "toolResult").length;
}

export default function fakeProviderExtension(pi: any): void {
  let inferenceStep = 0;

  pi.on("before_agent_start", async (event: any) => {
    appendTraceLog({
      hook: "before_agent_start",
      promptLength: typeof event?.prompt === "string" ? event.prompt.length : 0,
      systemPromptLength:
        typeof event?.systemPrompt === "string" ? event.systemPrompt.length : 0,
    });
  });

  pi.on("context", async (event: any) => {
    appendTraceLog({
      hook: "context",
      messageCount: Array.isArray(event?.messages) ? event.messages.length : 0,
    });
  });

  pi.registerCommand("trigger-ui-confirm", {
    description: "Test-only command triggering extension_ui_request confirm",
    handler: async (_args: string, ctx: any) => {
      const ok = await ctx.ui.confirm("Approve Action?", "Proceed with scoped mock check?");
      appendTraceLog({ hook: "ui_confirm", confirmed: ok });
      ctx.ui.notify(ok ? "UI confirmed" : "UI declined", "info");
    },
  });

  pi.registerProvider("harness-fake", {
    baseUrl: "http://127.0.0.1:0/fake",
    apiKey: "fake-offline-test-key",
    api: "harness-fake-api",
    models: [
      {
        id: "fake-1",
        name: "Harness Fake Model 1",
        reasoning: false,
        input: ["text"],
        cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
        contextWindow: 32000,
        maxTokens: 2048,
      },
    ],
    streamSimple(model: any, context: ContextLike, options?: any) {
      const stream = createAssistantMessageEventStream();
      const step = inferenceStep++;
      const activeToolNames = (context.tools ?? []).map((t) => t.name);
      const userText = extractUserText(context);
      const toolResultCount = countToolResults(context);

      void (async () => {
        const payloadSnapshot = {
          hook: "streamSimple",
          step,
          modelId: model.id,
          systemPrompt: context.systemPrompt ?? "",
          activeToolNames,
          messageCount: (context.messages ?? []).length,
          messages: context.messages ?? [],
        };
        if (typeof options?.onPayload === "function") {
          await options.onPayload(payloadSnapshot, model);
        }
        appendTraceLog(payloadSnapshot);

        const output: any = {
          role: "assistant",
          content: [],
          api: model.api,
          provider: model.provider,
          model: model.id,
          usage: {
            input: 120 + step * 10,
            output: 24,
            cacheRead: 0,
            cacheWrite: 0,
            totalTokens: 144 + step * 10,
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
          },
          stopReason: "stop",
          timestamp: Date.now(),
        };

        try {
          stream.push({ type: "start", partial: output });

          if (userText.includes("[SCENARIO:denied-tool]") && toolResultCount === 0) {
            const toolCall = {
              type: "toolCall",
              id: `tc-denied-${step}`,
              name: "forbidden_unregistered_shell",
              arguments: { cmd: "id" },
            };
            output.content.push(toolCall);
            output.stopReason = "toolUse";
            stream.push({ type: "toolcall_start", contentIndex: 0, partial: output });
            stream.push({ type: "toolcall_end", contentIndex: 0, toolCall, partial: output });
          } else if (userText.includes("[SCENARIO:dynamic-tools]")) {
            if (
              toolResultCount === 0 &&
              activeToolNames.includes("search_tools")
            ) {
              const toolCall = {
                type: "toolCall",
                id: `tc-search-${step}`,
                name: "search_tools",
                arguments: { query: "audit", capabilityTags: ["review_diff"] },
              };
              output.content.push(toolCall);
              output.stopReason = "toolUse";
              stream.push({ type: "toolcall_start", contentIndex: 0, partial: output });
              stream.push({ type: "toolcall_end", contentIndex: 0, toolCall, partial: output });
            } else if (
              toolResultCount === 1 &&
              activeToolNames.includes("activate_tools")
            ) {
              const toolCall = {
                type: "toolCall",
                id: `tc-activate-${step}`,
                name: "activate_tools",
                arguments: { toolIds: ["contract_inspect"] },
              };
              output.content.push(toolCall);
              output.stopReason = "toolUse";
              stream.push({ type: "toolcall_start", contentIndex: 0, partial: output });
              stream.push({ type: "toolcall_end", contentIndex: 0, toolCall, partial: output });
            } else if (
              toolResultCount === 2 &&
              activeToolNames.includes("contract_inspect")
            ) {
              const toolCall = {
                type: "toolCall",
                id: `tc-use-${step}`,
                name: "contract_inspect",
                arguments: { target: "contracts/api.json" },
              };
              output.content.push(toolCall);
              output.stopReason = "toolUse";
              stream.push({ type: "toolcall_start", contentIndex: 0, partial: output });
              stream.push({ type: "toolcall_end", contentIndex: 0, toolCall, partial: output });
            } else {
              const text = `DYNAMIC_TOOLS_OK active=[${activeToolNames.join(",")}]`;
              output.content.push({ type: "text", text });
              stream.push({ type: "text_start", contentIndex: 0, partial: output });
              stream.push({ type: "text_delta", contentIndex: 0, delta: text, partial: output });
              stream.push({ type: "text_end", contentIndex: 0, content: text, partial: output });
            }
          } else {
            const text = userText.includes("[SCENARIO:denied-tool]")
              ? "DENIED_OBSERVED"
              : `FAKE_PROVIDER_OK tools=${activeToolNames.length}`;
            output.content.push({ type: "text", text });
            stream.push({ type: "text_start", contentIndex: 0, partial: output });
            stream.push({ type: "text_delta", contentIndex: 0, delta: text, partial: output });
            stream.push({ type: "text_end", contentIndex: 0, content: text, partial: output });
          }

          stream.push({ type: "done", reason: output.stopReason, message: output });
          stream.end();
        } catch (err) {
          output.stopReason = options?.signal?.aborted ? "aborted" : "error";
          output.errorMessage = err instanceof Error ? err.message : String(err);
          stream.push({ type: "error", reason: output.stopReason, error: output });
          stream.end();
        }
      })();

      return stream;
    },
  });
}
