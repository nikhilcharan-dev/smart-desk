/**
 * Parse AI output into a structured command plan.
 * Strategy:
 *   1. Try strict format: `N. \`command\` - description`
 *   2. Fallback: numbered lines with backtick-wrapped commands (no dash separator)
 *   3. Fallback: extract ```bash code blocks
 * Sanitises extracted commands by stripping comments/explanations that
 * the LLM occasionally leaks inside backticks.
 */
function sanitizeCommand(raw) {
    // Strip leading/trailing whitespace
    let cmd = raw.trim();
    // Remove inline comments the LLM sometimes appends (e.g. "apt update # updates packages")
    // But keep comments that are part of real shell syntax (heredocs, sed, etc.)
    // Simple heuristic: only strip if the comment looks like natural language
    cmd = cmd.replace(/\s+#\s+[A-Z][a-z].*$/gm, '');
    // Remove leading "Run: " or "Execute: " prefixes
    cmd = cmd.replace(/^(?:Run|Execute|Then|Next|First|Finally)[:\s]+/i, '');
    // Remove wrapping backticks if the LLM double-wrapped
    cmd = cmd.replace(/^`+|`+$/g, '');
    return cmd.trim();
}

export function parsePlan(content) {
    const commands = [];
    let match;

    // Strategy 0: ```opsplan fenced JSON block — the primary, most reliable
    // format (see the system prompt). Falls through to the regex-based
    // strategies below if the model didn't follow it or emitted malformed JSON.
    const opsplanMatch = /```opsplan\s*\n([\s\S]*?)```/.exec(content);
    if (opsplanMatch) {
        try {
            const parsed = JSON.parse(opsplanMatch[1].trim());
            if (Array.isArray(parsed)) {
                const jsonCommands = parsed
                    .filter(item => item && typeof item.command === "string" && item.command.trim())
                    .map(item => ({
                        text: sanitizeCommand(item.command),
                        description: typeof item.description === "string" ? item.description.trim() : "",
                        status: "pending",
                        enabled: true,
                        editing: false,
                        exitCode: null,
                        duration: null,
                    }));
                if (jsonCommands.length > 0) return jsonCommands;
            }
        } catch {
            // Malformed JSON — fall through to the regex-based strategies.
        }
    }

    // Strategy 1: Strict format — N. `command` - description
    const strictRegex = /^\d+\.\s+`([^`]+)`\s*[-–—]\s*(.+)$/gm;
    while ((match = strictRegex.exec(content)) !== null) {
        const cmd = sanitizeCommand(match[1]);
        if (cmd) {
            commands.push({
                text: cmd,
                description: match[2].trim(),
                status: "pending",
                enabled: true,
                editing: false,
                exitCode: null,
                duration: null,
            });
        }
    }
    if (commands.length > 0) return commands;

    // Strategy 2: Numbered list with backtick commands but no dash
    // e.g. "1. `apt update`" or "1. `apt update` updates the package list"
    const looseRegex = /^\d+\.\s+`([^`]+)`(?:\s*[-–—]?\s*(.*))?$/gm;
    while ((match = looseRegex.exec(content)) !== null) {
        const cmd = sanitizeCommand(match[1]);
        if (cmd) {
            commands.push({
                text: cmd,
                description: (match[2] || "").trim(),
                status: "pending",
                enabled: true,
                editing: false,
                exitCode: null,
                duration: null,
            });
        }
    }
    if (commands.length > 0) return commands;

    // Strategy 3: Extract ```bash code blocks.
    // Treat each block as ONE command, not one-per-line — a block may be a
    // single multi-line script (loop, if/else, heredoc) that splitting would shred.
    const bashRegex = /```(?:bash|sh)?\s*\n([\s\S]*?)```/g;
    while ((match = bashRegex.exec(content)) !== null) {
        const block = match[1].trim();
        if (block) {
            commands.push({
                text: sanitizeCommand(block),
                description: "",
                status: "pending",
                enabled: true,
                editing: false,
                exitCode: null,
                duration: null,
            });
        }
    }
    return commands.length > 0 ? commands : null;
}
