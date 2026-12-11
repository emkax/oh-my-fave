import assert from "node:assert/strict";
import test from "node:test";
import harnessBridge from "../src/harness-bridge.ts";

test("bridge blocks user_bash, redacts secrets, aborts context on gateway reject, and updates active tools", async (t) => {
  process.env.HARNESS_GATEWAY_URL = "http://127.0.0.1:1";
  process.env.HARNESS_SESSION_TOKEN = "test-token";

  let contextShouldDeny = false;
  let activeTools = [];

  t.mock.method(globalThis, "fetch", async (url) => {
    const s = String(url);
    if (s.endsWith("/tools")) {
      return Response.json({
        runtimeEnabled: true,
        tools: [
          {
            serverId: "harness-control",
            name: "search_tools",
            description: "Search",
            inputSchema: {},
            active: true,
          },
          {
            serverId: "harness-control",
            name: "activate_tools",
            description: "Activate",
            inputSchema: {},
            active: true,
          },
          {
            serverId: "local-workspace",
            name: "read_file",
            description: "Read",
            inputSchema: {},
            active: true,
          },
          {
            serverId: "local-workspace",
            name: "contract_inspect",
            description: "Inspect",
            inputSchema: {},
            active: false,
          },
        ],
      });
    }
    if (s.endsWith("/inventory")) {
      return Response.json({ ok: true });
    }
    if (s.endsWith("/context")) {
      if (contextShouldDeny) {
        return Response.json({ error: "stale contract revision" }, { status: 409 });
      }
      return Response.json({ messages: [{ role: "user", content: "hi" }] });
    }
    if (s.endsWith("/tools/activate")) {
      return Response.json({
        activeTools: ["search_tools", "activate_tools", "read_file", "contract_inspect"],
      });
    }
    return Response.json({ ok: true });
  });

  const handlers = new Map();
  const registeredTools = new Map();
  harnessBridge({
    on: (event, handler) => handlers.set(event, handler),
    registerTool: (def) => registeredTools.set(def.name, def),
    setActiveTools: (names) => {
      activeTools = [...names];
    },
    getActiveTools: () => [...activeTools],
    getAllTools: () =>
      Array.from(registeredTools.keys()).map((name) => ({
        name,
        sourceInfo: { source: "extension" },
      })),
  });

  await handlers.get("session_start")({ reason: "startup" }, { mode: "rpc", ui: {} });
  assert.deepEqual(activeTools, ["search_tools", "activate_tools", "read_file"]);

  // 1. user_bash is always blocked
  const bashRes = await handlers.get("user_bash")({ command: "whoami" }, {});
  assert.equal(bashRes.result.exitCode, 126);

  // 2. tool_call blocks unknown AND currently inactive authorized tools
  const unknownBlock = await handlers.get("tool_call")({
    toolName: "raw_bash",
    toolCallId: "1",
    input: {},
  });
  assert.equal(unknownBlock.block, true);
  assert.equal(unknownBlock.terminate, true);

  const inactiveBlock = await handlers.get("tool_call")({
    toolName: "contract_inspect",
    toolCallId: "2",
    input: {},
  });
  assert.equal(inactiveBlock.block, true);

  // 3. activate_tools updates activeTools immediately via pi.setActiveTools
  const actTool = registeredTools.get("activate_tools");
  await actTool.execute("tc-act", { toolIds: ["contract_inspect"] });
  assert.ok(activeTools.includes("contract_inspect"));

  // 4. tool_result scrubs secret tokens cleanly
  const scrubbed = await handlers.get("tool_result")({
    toolName: "read_file",
    toolCallId: "3",
    content: [{ type: "text", text: "token=ghp_123456789012345678901234567890123456" }],
  });
  assert.ok(scrubbed.content[0].text.includes("[REDACTED]"));
  assert.ok(!scrubbed.content[0].text.includes("ghp_123456"));

  // 5. context hook calls ctx.abort() fail-closed when gateway rejects
  let aborted = false;
  contextShouldDeny = true;
  await handlers.get("context")(
    { messages: [] },
    {
      abort: () => {
        aborted = true;
      },
    }
  );
  assert.equal(aborted, true);
});
