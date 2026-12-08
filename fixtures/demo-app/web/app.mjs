export class TaskViewModel {
  constructor(apiClient) {
    this.apiClient = apiClient;
    this.state = { status: "empty", items: [], error: null };
  }

  async load() {
    this.state = { status: "loading", items: this.state.items, error: null };
    try {
      const items = await this.apiClient.listTasks();
      this.state = {
        status: items.length === 0 ? "empty" : "success",
        items,
        error: null,
      };
    } catch (err) {
      this.state = { status: "error", items: [], error: String(err?.message ?? err) };
    }
    return this.state;
  }

  async submit(title) {
    this.state = { status: "loading", items: this.state.items, error: null };
    const res = await this.apiClient.createTask({ title });
    if (res.status !== 201) {
      this.state = {
        status: "error",
        items: this.state.items,
        error: res.body?.error ?? "Unknown error",
      };
      return this.state;
    }
    const items = await this.apiClient.listTasks();
    this.state = { status: "success", items, error: null };
    return this.state;
  }

  renderAriaSummary() {
    if (this.state.status === "loading") return '<div role="status">Loading tasks...</div>';
    if (this.state.status === "error") return `<div role="alert">${this.state.error}</div>`;
    if (this.state.status === "empty") return '<div role="status">No tasks yet</div>';
    return `<ul aria-label="Task list">${this.state.items.map((t) => `<li>${t.title}</li>`).join("")}</ul>`;
  }
}
