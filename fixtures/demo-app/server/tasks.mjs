export class TaskStore {
  constructor() {
    this.tasks = [];
    this.nextId = 1;
  }

  listTasks() {
    return [...this.tasks];
  }

  createTask(input) {
    if (!input || typeof input.title !== "string" || input.title.trim().length === 0) {
      return {
        status: 400,
        body: { error: "title is required" },
      };
    }
    if (process.env.DEMO_INJECT_DEFECT === "1") {
      return {
        status: 500,
        body: { error: "injected defect: simulated persistence failure" },
      };
    }
    const task = {
      id: this.nextId++,
      title: input.title.trim(),
      completed: false,
    };
    this.tasks.push(task);
    return {
      status: 201,
      body: task,
    };
  }
}
