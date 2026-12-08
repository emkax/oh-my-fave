import test from "node:test";
import assert from "node:assert/strict";
import { TaskStore } from "../server/tasks.mjs";
import { TaskViewModel } from "../web/app.mjs";

test("end-to-end backend + frontend task flow adheres to contract", async () => {
  const store = new TaskStore();
  const apiClient = {
    async listTasks() {
      return store.listTasks();
    },
    async createTask(payload) {
      return store.createTask(payload);
    },
  };
  const vm = new TaskViewModel(apiClient);
  const res = await vm.submit("Verify E2E flow");
  assert.equal(res.status, "success");
  assert.equal(res.items.length, 1);
  assert.equal(res.items[0].title, "Verify E2E flow");
});
