// Pi invokes Brain only for interactive terminal sessions. Never send a transcript, only its path.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";

// brain install --pi pins the executable and database here.
const BRAIN = "brain";
const ARGS = ["_hook", "pi"];

function hook(event: object, args = ARGS): Promise<string | undefined> {
  // pi.exec has no stdin option. Keep the prompt out of argv and shell history.
  return new Promise<string | undefined>((resolve) => {
    const proc = execFile(BRAIN, args, { timeout: 500, maxBuffer: 4096 }, (error, stdout) => {
      if (error || !stdout || Buffer.byteLength(stdout) > 512) return resolve(undefined);
      try {
        const result = JSON.parse(stdout).hookSpecificOutput;
        const hint = result?.hookEventName === "UserPromptSubmit" && result.additionalContext;
        resolve(typeof hint === "string" ? hint : undefined);
      } catch {
        resolve(undefined);
      }
    });
    proc.stdin?.on("error", () => resolve(undefined));
    proc.stdin?.end(JSON.stringify(event));
  }).catch(() => undefined);
}

// Brain keeps the start and the end of a long text, so it needs both. This only
// keeps an event below Brain's own limit of 1 MiB, even if JSON escapes every character.
const HALF = 65536;
function excerpt(text: string): string {
  if (text.length <= 2 * HALF) return text.toWellFormed();
  const [start, end] = [text.slice(0, HALF), text.slice(-HALF)];
  return start.replace(/\p{Surrogate}$/u, "") + end.replace(/^\p{Surrogate}/u, "");
}

// Only the tools that change files or run commands.
const TOOLS = ["bash", "write", "edit"];

type Turn = {
  id: string;
  prompt: string;
  answer?: string;
  truncated?: boolean;
  failed?: boolean;
};

export default function (pi: ExtensionAPI) {
  let session: { session_id: string; cwd: string; origin: string; transcript_path?: string } | undefined;
  let pending: { text: string; attached: boolean } | undefined;
  let queued: { text: string; interactive: boolean; attached: boolean }[] = [];
  let turn: Turn | undefined;
  // The end of a call has no arguments, so keep them from its start.
  const calls = new Map<string, object>();
  const sending = new Set<Promise<unknown>>();

  function reset() {
    session = undefined;
    turn = undefined;
    pending = undefined;
    queued = [];
    calls.clear();
  }

  // Pi waits for a handler without a limit. Never hold up a tool for its record.
  function record(event: object) {
    const sent = hook(event, ARGS.with(-2, "_trail")).finally(() => sending.delete(sent));
    sending.add(sent);
  }

  pi.on("session_shutdown", async () => {
    reset();
    // Each of these gives up after its own timeout.
    await Promise.all(sending);
  });
  pi.on("session_start", async (event, ctx) => {
    reset();
    if (ctx.mode !== "tui") return;
    const fresh = (event.reason === "startup" || event.reason === "new") &&
      !ctx.sessionManager.getBranch().some((e) => e.type === "message");
    session = { session_id: ctx.sessionManager.getSessionId(), cwd: ctx.cwd, origin: "interactive",
      // Undefined with --no-session. Brain ignores it unless the project opted in.
      transcript_path: ctx.sessionManager.getSessionFile() };
    await hook({ ...session, hook_event_name: "SessionStart", source: fresh ? "startup" : "resume" });
  });

  pi.on("input", (event) => {
    if (!session) return;
    const attached = !!event.images?.length;
    const interactive = event.source === "interactive" && (!!event.text.trim() || attached);
    if (event.streamingBehavior) {
      queued.push({ text: event.text, interactive, attached });
    } else {
      pending = interactive ? { text: event.text, attached } : undefined;
    }
  });

  async function submit(prompt: string, attached: boolean) {
    const current = { id: randomUUID(), prompt };
    turn = current;
    const text = excerpt(prompt);
    const hint = await hook({
      ...session, hook_event_name: "UserPromptSubmit", turn_id: current.id, prompt: text,
      attachments: attached ? [true] : undefined, truncated: text !== prompt,
    });
    if (turn === current && !attached && text === prompt) return hint;
  }

  pi.on("before_agent_start", async (event) => {
    if (!session || event.messageType !== "user" || !pending) return;
    const { text, attached } = pending;
    pending = undefined;
    // Expanded templates and extension-generated prompts have no reliable human provenance.
    if (event.prompt !== text) return;
    const content = await submit(text, attached || !!event.images?.length);
    if (content) return { message: { customType: "brain-brief", content, display: false } };
  });

  pi.on("message_end", async ({ message }) => {
    if (!session) return;
    if (message.role === "user") {
      // Pi delivers queued steering directly as user messages, without before_agent_start.
      const text = typeof message.content === "string" ? message.content :
        message.content.filter((part) => part.type === "text").map((part) => part.text).join("\n");
      const index = queued.findIndex((item) => item.text === text);
      const matched = index >= 0 ? queued.splice(index, 1)[0] : undefined;
      if (matched?.interactive) {
        const image = Array.isArray(message.content) && message.content.some((part) => part.type === "image");
        await submit(text, matched.attached || image);
      } else if (matched || turn?.prompt !== text) {
        // Do not attach a synthetic turn's answer to an earlier human request.
        turn = undefined;
      }
    } else if (turn && message.role === "assistant") {
      turn.failed = message.stopReason === "error" || message.stopReason === "aborted";
      const text = message.content.filter((part) => part.type === "text").map((part) => part.text).join("\n");
      turn.answer = turn.failed ? undefined : excerpt(text);
      turn.truncated = turn.answer !== text || message.stopReason === "length";
    }
  });

  pi.on("tool_execution_start", ({ toolCallId, toolName, args }) => {
    if (!session || !turn || !TOOLS.includes(toolName)) return;
    const shell = toolName === "bash";
    const text = shell ? args?.command : args?.path;
    if (typeof text !== "string") return;
    // Never the content of an edit.
    const call = {
      ...session, turn_id: turn.id, tool_use_id: toolCallId, tool_name: toolName,
      tool_input: shell ? { command: excerpt(text) } : { path: text },
    };
    calls.set(toolCallId, call);
    if (shell) record({ ...call, hook_event_name: "PreToolUse" });
  });

  pi.on("tool_execution_end", ({ toolCallId, result, isError }) => {
    const call = calls.get(toolCallId);
    calls.delete(toolCallId);
    if (!call) return;
    // Only the exit code of the result, never its text.
    record({
      ...call, hook_event_name: isError ? "PostToolUseFailure" : "PostToolUse",
      exit_code: result?.structuredContent?.exit_code,
    });
  });

  // agent_end may precede an automatic retry. Only the final settled answer counts.
  pi.on("agent_settled", async ({ aborted }) => {
    const completed = turn;
    turn = undefined;
    queued = [];
    if (!session || !completed) return;
    const failed = aborted || completed.failed;
    await hook({
      ...session, turn_id: completed.id, hook_event_name: failed ? "Interrupt" : "Stop",
      last_assistant_message: failed ? null : completed.answer || null,
      truncated: !failed && completed.truncated,
    });
  });
}
