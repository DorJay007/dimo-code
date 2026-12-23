/**
 * Granular tool permission gate:
 * - Read-only tools execute immediately.
 * - Mutating tools (edit, write, delete_file, bash, remember, mutating MCP tools)
 *   require explicit user approval unless `autoApprove` is enabled (`--auto` / `-y` / `/auto`)
 *   or the specific tool has been allow-listed for the current session.
 */
export class PermissionGate {
  constructor({ autoApprove = false, promptApproval = null } = {}) {
    this.autoApprove = Boolean(autoApprove);
    this.allowedTools = new Set();
    this.promptApproval = promptApproval;
  }

  setAutoApprove(flag) {
    this.autoApprove = Boolean(flag);
  }

  allowToolForSession(toolName) {
    this.allowedTools.add(String(toolName || ""));
  }

  async check(tool, args, diff) {
    if (!tool?.mutating) return { approved: true };
    if (this.autoApprove || this.allowedTools.has(tool.name)) return { approved: true };

    if (typeof this.promptApproval !== "function") {
      return {
        approved: false,
        reason: `Tool "${tool.name}" requires confirmation in non-interactive mode. Pass --auto / -y to allow automatic execution.`
      };
    }

    const preview = typeof tool.preview === "function"
      ? tool.preview(args)
      : `${tool.name}(${JSON.stringify(args || {}).slice(0, 120)})`;

    const decision = await this.promptApproval({ toolName: tool.name, args, preview, diff });
    if (decision === "allow_all") {
      this.autoApprove = true;
      return { approved: true };
    }
    if (decision === "allow_tool") {
      this.allowedTools.add(tool.name);
      return { approved: true };
    }
    if (decision === "allow" || decision === true) {
      return { approved: true };
    }
    const detail = typeof decision === "object" && decision?.reason ? decision.reason : "User denied execution.";
    return { approved: false, reason: detail };
  }
}
