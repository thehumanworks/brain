// A single optional reference on the first real prompt of a new interactive session.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { execFile } from "node:child_process";

// `brain install --pi` pins the executable and any explicit --db.
const BRAIN = process.env.BRAIN_BIN || "brain";
const ARGS = ["brief", "--hook"];

function lookup(event: object): Promise<string | undefined> {
  return new Promise((resolve) => {
    // pi.exec has no stdin option. Keep the prompt out of argv and shell history.
    const proc = execFile(BRAIN, ARGS, { timeout: 5000, maxBuffer: 4096 }, (error, stdout) => {
      if (error || Buffer.byteLength(stdout) > 512) return resolve(undefined);
      try {
        const data = JSON.parse(stdout).hookSpecificOutput;
        const hint = data?.hookEventName === "UserPromptSubmit" && data.additionalContext;
        resolve(typeof hint === "string" ? hint : undefined);
      } catch {
        resolve(undefined);
      }
    });
    proc.stdin?.on("error", () => resolve(undefined));
    proc.stdin?.end(JSON.stringify(event));
  });
}

export default function (pi: ExtensionAPI) {
  let pending = false;

  pi.on("session_start", (event, ctx) => {
    pending = ctx.mode === "tui" && (event.reason === "startup" || event.reason === "new") &&
      !ctx.sessionManager.getBranch().some((e) => e.type === "message");
  });

  pi.on("before_agent_start", async (event, ctx) => {
    if (!pending || event.messageType !== "user") return;
    pending = false;
    if (event.prompt.length > 4096) return;
    const content = await lookup({
      hook_event_name: "PiFirstPrompt",
      session_id: ctx.sessionManager.getSessionId(),
      cwd: ctx.cwd,
      prompt: event.prompt,
    }).catch(() => undefined);
    // The transcript parser ignores this custom type to prevent feedback.
    if (content) return { message: { customType: "brain-brief", content, display: false } };
  });
}
