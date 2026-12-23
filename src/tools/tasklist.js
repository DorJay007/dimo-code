export class TaskStore {
  constructor() {
    this.tasks = [];
    this.nextId = 1;
  }

  formatMarkdown() {
    if (!this.tasks.length) return "Task list is empty.";
    const icons = { pending: "[ ]", in_progress: "[/]", done: "[x]", cancelled: "[-]" };
    return this.tasks
      .map((t) => `${icons[t.status] || "[ ]"} #${t.id} ${t.title}${t.notes ? ` — ${t.notes}` : ""}`)
      .join("\n");
  }

  add(items) {
    const created = [];
    for (const item of items || []) {
      const title = String(item?.title || item?.name || "").trim();
      if (!title) continue;
      const task = {
        id: String(this.nextId++),
        title,
        status: ["pending", "in_progress", "done", "cancelled"].includes(item?.status) ? item.status : "pending",
        notes: String(item?.notes || "").trim()
      };
      this.tasks.push(task);
      created.push(task);
    }
    return created;
  }

  update(updates) {
    let changed = 0;
    for (const u of updates || []) {
      const id = String(u?.id || "").trim();
      const target = this.tasks.find((t) => t.id === id);
      if (!target) continue;
      if (u.title) target.title = String(u.title).trim();
      if (["pending", "in_progress", "done", "cancelled"].includes(u.status)) target.status = u.status;
      if (u.notes !== undefined) target.notes = String(u.notes).trim();
      changed++;
    }
    return changed;
  }

  clear() {
    this.tasks = [];
  }
}

export function createTasklistTool(store = new TaskStore()) {
  return {
    name: "tasklist",
    mutating: false,
    description: "Manage a structured session task list for multi-step coding work (`view`, `add`, `update`, `clear`).",
    parameters: {
      type: "object",
      properties: {
        action: { type: "string", enum: ["view", "add", "update", "clear"] },
        tasks: {
          type: "array",
          description: "Tasks for `add` or `update`.",
          items: {
            type: "object",
            properties: {
              id: { type: "string" },
              title: { type: "string" },
              status: { type: "string", enum: ["pending", "in_progress", "done", "cancelled"] },
              notes: { type: "string" }
            }
          }
        }
      },
      required: ["action"]
    },
    preview(args) {
      const action = String(args?.action || "view");
      const count = Array.isArray(args?.tasks) ? args.tasks.length : 0;
      return count > 0 ? `${action} (${count} 项)` : action;
    },
    async execute(args) {
      const action = String(args?.action || "view");
      if (action === "add") {
        const added = store.add(args?.tasks);
        return { content: `Added ${added.length} task(s).\n\n${store.formatMarkdown()}`, isError: false };
      }
      if (action === "update") {
        const changed = store.update(args?.tasks);
        return { content: `Updated ${changed} task(s).\n\n${store.formatMarkdown()}`, isError: false };
      }
      if (action === "clear") {
        store.clear();
        return { content: "Task list cleared.", isError: false };
      }
      return { content: store.formatMarkdown(), isError: false };
    }
  };
}
