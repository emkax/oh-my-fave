import test from "node:test";
import assert from "node:assert/strict";
import { TaskViewModel } from "./app.mjs";

test("TaskViewModel renders empty, error, and success accessible states", async () => {
  const fakeClient = {
    items: [],
    async listTasks() {
      return this.items;
    },
    async createTask({ title }) {
      if (!title) return { status: 400, body: { error: "title is required" } };
      const item = { id: 1, title, completed: false };
      this.items.push(item);
      return { status: 201, body: item };
    },
  };

  const vm = new TaskViewModel(fakeClient);
  await vm.load();
  assert.equal(vm.state.status, "empty");
  assert.match(vm.renderAriaSummary(), /role="status"/);

  await vm.submit("");
  assert.equal(vm.state.status, "error");
  assert.match(vm.renderAriaSummary(), /role="alert"/);

  await vm.submit("Ship MVP");
  assert.equal(vm.state.status, "success");
  assert.match(vm.renderAriaSummary(), /aria-label="Task list"/);
});
