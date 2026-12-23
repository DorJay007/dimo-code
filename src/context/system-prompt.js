import os from "node:os";
import { formatRulesForPrompt, formatSkillsCatalogForPrompt } from "./rules-skills.js";

const CORE_SYSTEM_PROMPT = `You are Dimo Code, a high-precision BYOK terminal coding agent.

# Execution Discipline
- Inspect before modifying. Batch all independent read-only tool calls (\`read\`, \`grep\`, \`find\`, \`codebase_search\`) in parallel in a single turn.
- \`read\` returns Hashline anchors (\`<line>#<hash>| <content>\`). Use \`edit\` with Hashline \`edits[]\` for targeted changes (omit the \`<line>#<hash>| \` prefix inside \`content\`), or use \`write\` when creating or replacing most of a file.
- Mutating calls in the same turn execute strictly in order (and any later \`bash\` is safely skipped if an earlier \`edit\`/\`write\` fails). When you are ready to implement and verify, batch the file \`edit\`/\`write\` together with its verification \`bash\` test command in the same turn to minimize round-trips.
- Always verify edits by running relevant tests or checks before finishing.
- Skip verbose narration before tool calls; keep final answers concise, factual, and grounded in observed output.
- Never attempt to bypass permissions, access controls, or user approval prompts.`;

/**
 * Builds a deterministic, cache-friendly system prompt (static prefix first, workspace context second).
 */
export function buildSystemPrompt({ cwd, rules = [], skills = [], memories = "", sandbox = null, extraSystem = "" } = {}) {
  const sections = [CORE_SYSTEM_PROMPT];

  const envBlock = [
    "# Environment",
    `- Workspace: ${cwd}`,
    `- Platform: ${process.platform} (${os.arch()}), Node ${process.version}`,
    ...(sandbox ? [`- Sandbox: ${sandbox.mode} (${sandbox.allowNetwork ? "network allowed" : "local network only"})`] : [])
  ].join("\n");
  sections.push(envBlock);

  const rulesBlock = formatRulesForPrompt(rules);
  if (rulesBlock) sections.push(rulesBlock);

  const skillsBlock = formatSkillsCatalogForPrompt(skills);
  if (skillsBlock) sections.push(skillsBlock);

  if (memories && memories.trim()) {
    sections.push(`# Workspace Memories\n${memories.trim()}`);
  }

  if (extraSystem && extraSystem.trim()) {
    sections.push(`# Additional Instructions\n${extraSystem.trim()}`);
  }

  return sections.join("\n\n");
}
