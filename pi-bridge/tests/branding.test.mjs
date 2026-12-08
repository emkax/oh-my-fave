import assert from "node:assert/strict";
import test from "node:test";
import harnessBridge from "../src/harness-bridge.ts";

test("session start shows the OhMyFAVE welcome screen only in interactive Pi", async (t) => {
  process.env.HARNESS_GATEWAY_URL = "http://127.0.0.1:1";
  process.env.HARNESS_SESSION_TOKEN = "test-token";
  process.env.HARNESS_INTERACTIVE_ROLE = "back-end";
  t.mock.method(globalThis, "fetch", async () => Response.json({ tools: [] }));

  const handlers = new Map();
  harnessBridge({
    on: (event, handler) => handlers.set(event, handler),
    setActiveTools: () => {},
    getActiveTools: () => [],
    getAllTools: () => [],
  });

  const theme = { fg: (_color, text) => text, bold: (text) => text };
  for (const mode of ["tui", "rpc", "json", "print"]) {
    const statuses = [];
    const headers = [];
    const ctx = {
      mode,
      ui: {
        setHeader: (factory) => headers.push(factory(undefined, theme)),
        setStatus: (...args) => statuses.push(args),
      },
    };
    await handlers.get("session_start")({ reason: "startup" }, ctx);
    assert.deepEqual(statuses, mode === "tui" ? [["ohmyfave", "✦ OhMyFAVE"]] : [], mode);
    assert.equal(headers.length, mode === "tui" ? 1 : 0, mode);

    for (const header of headers) {
      const wide = header.render(80).join("\n");
      assert.match(wide, /╭──────╮/);
      assert.match(wide, /▙━✦/);
      assert.match(wide, /back-end · Tool preview/);
      assert.match(wide, /\/model  Choose model/);
      assert.match(wide, /\/quit  Back to launcher/);

      const compact = header.render(38);
      assert.ok(compact.includes("▙━✦  OhMyFAVE"));
      assert.ok(compact.includes("/quit  Back to launcher"));
      assert.ok(compact.every((line) => line.length <= 38));
      assert.ok(header.render(10).every((line) => line.length <= 10));
    }
  }
});
