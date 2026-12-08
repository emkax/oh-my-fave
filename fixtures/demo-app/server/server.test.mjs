import test from "node:test";
import assert from "node:assert/strict";
import { TaskStore } from "./tasks.mjs";

test("createTask validates empty title with 400", () => {
  const store = new TaskStore();
  const res = store.createTask({ title: "   " });
  assert.equal(res.status, 400);
});

test("createTask stores valid task and returns 201", () => {
  const store = new TaskStore();
  const res = store.createTask({ title: "Write integration tests" });
  assert.equal(res.status, 201);
  assert.equal(res.body.title, "Write integration tests");
  assert.equal(store.listTasks().length, 1);
});
