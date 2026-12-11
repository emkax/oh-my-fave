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

test("bridge registers native workflow commands, dispatches /plan once, and pre-fills /workflows without auto-launch", async (t) => {
  process.env.HARNESS_GATEWAY_URL = "http://127.0.0.1:2";
  process.env.HARNESS_SESSION_TOKEN = "wf-token";

  const posted = [];
  t.mock.method(globalThis, "fetch", async (url, init) => {
    const s = String(url);
    if (s.endsWith("/tools")) {
      return Response.json({ runtimeEnabled: true, workflowsEnabled: true, tools: [] });
    }
    if (s.endsWith("/workflows/catalog")) {
      return Response.json({
        workflows: [
          {
            id: "plan",
            wf_id: "WF-02",
            command: "plan",
            resolved_command: "plan",
            resolved_aliases: [],
            priority: "P0",
            mutation_class: "scoped_local_write",
            available_for_role: true,
            argument_hint: "<brief-or-path>",
            summary: "Create validated plan",
          },
        ],
      });
    }
    if (s.endsWith("/workflows/run")) {
      posted.push(JSON.parse(init.body));
      return Response.json({
        run_id: "wf-plan-1",
        resolved_command: "plan",
        state: "waiting_approval",
        verdict: "pending",
      });
    }
    return Response.json({ ok: true });
  });

  const handlers = new Map();
  const commands = new Map();
  const sentMessages = [];
  let editorText = "";

  harnessBridge({
    on: (event, handler) => handlers.set(event, handler),
    registerTool: () => {},
    registerCommand: (name, opts) => commands.set(name, opts),
    sendMessage: (msg, opts) => sentMessages.push({ msg, opts }),
    setActiveTools: () => {},
    getActiveTools: () => [],
    getAllTools: () => [],
  });

  await handlers.get("session_start")(
    { reason: "startup" },
    {
      mode: "tui",
      ui: {
        setHeader: () => {},
        setStatus: () => {},
        setWidget: () => {},
        notify: () => {},
        select: async (_title, opts) => opts[0],
        setEditorText: (txt) => {
          editorText = txt;
        },
      },
    }
  );

  assert.ok(commands.has("plan"));
  assert.ok(commands.has("workflows"));
  assert.ok(commands.has("workflow-status"));
  assert.ok(commands.has("workflow-resume"));
  assert.ok(commands.has("workflow-cancel"));

  await commands.get("workflows").handler("", {
    mode: "tui",
    ui: {
      select: async (_title, opts) => opts[0],
      setEditorText: (txt) => {
        editorText = txt;
      },
    },
  });
  assert.equal(editorText, "/plan ");
  assert.equal(posted.length, 0);

  await commands.get("plan").handler("Build password reset", {
    mode: "rpc",
    ui: { notify: () => {} },
  });
  assert.equal(posted.length, 1);
  assert.equal(posted[0].command, "plan");
  assert.equal(posted[0].args, "Build password reset");
  assert.equal(sentMessages[0].opts.triggerTurn, false);
});
