// Exercise the actual Pi callback and subprocess boundary without a Pi account or user settings.
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

// policy: events.pi, skip.pi-batch, filter.tool-output, trail.events, trail.no-output
test("Pi records user turns and only the settled assistant text", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "brain pi "));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const executable = join(dir, "brain");
  const extension = join(dir, "brain-brief.ts");
  const log = join(dir, "events");
  const source = await readFile(new URL("../integrations/pi/brain-brief.ts", import.meta.url), "utf8");
  await writeFile(extension, source.replace('const BRAIN = "brain";',
    () => 'const BRAIN = ' + JSON.stringify(executable) + ';'));
  await writeFile(executable, `#!${process.execPath}
    const fs = require("node:fs");
    const event = JSON.parse(fs.readFileSync(0, "utf8"));
    fs.appendFileSync(__dirname + "/events", JSON.stringify([process.argv.slice(2),event]) + "\\n");
    if (event.prompt === "broken") console.log("{");
    if (event.prompt === "huge") console.log("x".repeat(4097));
    if (event.prompt === "continue") console.log(JSON.stringify({
      hookSpecificOutput: {hookEventName: "UserPromptSubmit", additionalContext: "brain resume --open h.test --json"}
    }));
  `, { mode: 0o700 });

  const callbacks = {};
  const { default: setup } = await import(pathToFileURL(extension));
  setup({ on: (name, callback) => { callbacks[name] = callback; } });
  let file; // undefined with --no-session
  const start = (reason, mode = "tui", branch = []) => callbacks.session_start({ reason }, {
    mode, cwd: dir, sessionManager: { getBranch: () => branch, getSessionId: () => "local", getSessionFile: () => file },
  });
  const input = (text, source = "interactive", streamingBehavior) =>
    callbacks.input({ source, text, streamingBehavior });
  const before = (prompt) => callbacks.before_agent_start({ prompt, messageType: "user" });
  const message = (role, text, stopReason) => callbacks.message_end({
    message: { role, stopReason, content: [{ type: "text", text }, { type: "thinking", thinking: "skip" }] },
  });
  const settle = (aborted = false) => callbacks.agent_settled({ aborted });
  const events = async () => (await readFile(log, "utf8")).trim().split("\n").map((line) => {
    const [args, event] = JSON.parse(line);
    assert.deepEqual(args, [event.tool_name ? "_trail" : "_hook", "pi"]);
    assert.equal(event.cwd, dir);
    assert.equal(event.session_id, "local");
    return event;
  });

  await start("startup", "print");
  input("secret");
  assert.equal(await before("secret"), undefined);
  for (const reason of ["resume", "fork", "reload"]) await start(reason);
  await start("startup", "tui", [{ type: "message" }]);
  await start("new");
  for (const source of ["extension", "rpc"]) {
    input("secret", source);
    assert.equal(await before("secret"), undefined);
    await message("user", "secret");
    await message("assistant", "unrelated");
    await settle();
  }
  input("/template");
  assert.equal(await before("expanded text"), undefined);
  assert.equal(await before("continue"), undefined);
  assert.deepEqual((await events()).map(e => e.source), ["resume", "resume", "resume", "resume", "startup"]);

  input("continue");
  const replies = (await Promise.all([before("continue"), before("continue")])).filter(Boolean);
  assert.deepEqual(replies, [{ message: {
    customType: "brain-brief", content: "brain resume --open h.test --json", display: false,
  } }]);
  await message("user", "continue");
  await message("custom", "brain-brief");
  await message("assistant", "error details", "error");
  await message("toolResult", "secret");
  await message("assistant", "retried");
  await settle();
  await settle();
  const [submit, stop] = (await events()).slice(5);
  assert.equal(submit.hook_event_name, "UserPromptSubmit");
  assert.equal(submit.prompt, "continue");
  assert.ok(submit.turn_id);
  assert.equal(stop.hook_event_name, "Stop");
  assert.equal(stop.last_assistant_message, "retried");
  assert.equal(stop.turn_id, submit.turn_id);
  assert.equal((await events()).length, 7);

  input("start");
  await before("start");
  await message("user", "start");
  input("new goal", "interactive", "steer");
  await message("assistant", "old result");
  await message("user", "new goal");
  await message("assistant", "new result");
  await settle();
  const [first, next, result] = (await events()).slice(7);
  assert.equal(first.prompt, "start");
  assert.equal(next.prompt, "new goal");
  assert.notEqual(first.turn_id, next.turn_id);
  assert.equal(next.turn_id, result.turn_id);
  assert.equal(result.last_assistant_message, "new result");

  for (const prompt of ["broken", "huge"]) {
    input(prompt);
    assert.equal(await before(prompt), undefined);
    await message("assistant", "private failure", prompt === "broken" ? "error" : "stop");
    await settle(prompt === "huge");
    const last = (await events()).at(-1);
    assert.equal(last.hook_event_name, "Interrupt");
    assert.equal(last.last_assistant_message, null);
  }

  input("new task");
  await before("new task");
  input("robot", "extension", "followUp");
  await message("user", "robot");
  await message("assistant", "private reply");
  await settle();
  assert.equal((await events()).at(-1).hook_event_name, "UserPromptSubmit");
  input("left behind");
  assert.ok((await events()).every((e) => !("transcript_path" in e)));
  file = join(dir, "session.jsonl");
  await start("reload");
  await before("left behind");
  assert.equal((await events()).at(-1).source, "resume");
  const attachment = [{ type: "image", mimeType: "image/png", data: "secret" }];
  callbacks.input({ source: "interactive", text: "continue", images: attachment });
  assert.equal(await before("continue"), undefined);
  assert.deepEqual((await events()).at(-1).attachments, [true]);
  assert.equal((await events()).at(-1).transcript_path, file);
  await settle();
  assert.equal((await events()).at(-1).last_assistant_message, null);
  // The middle of a long text goes, and no half of a bee stays.
  const long = "continue" + " ".repeat(65527) + "🐝" + "\u0001".repeat(1 << 20) + "🐝" +
    "\u0001".repeat(65519) + " keep waiting 🐝";
  assert.ok(!long.slice(0, 65536).isWellFormed() && !long.slice(-65536).isWellFormed());
  input(long);
  await before(long);
  const cut = (await events()).at(-1);
  assert.equal(cut.truncated, true);
  assert.ok(cut.prompt.isWellFormed());
  assert.ok(cut.prompt.startsWith("continue ") && cut.prompt.endsWith("\u0001 keep waiting 🐝"));
  assert.ok(cut.prompt.length > 131000 && Buffer.byteLength(JSON.stringify(cut)) < 1 << 20);
  await message("assistant", long);
  await settle();
  assert.equal((await events()).at(-1).truncated, true);

  // Tool calls of a human turn, without waiting for Brain and without content.
  const from = (await events()).length;
  const begin = (toolCallId, toolName, args) => callbacks.tool_execution_start({ toolCallId, toolName, args });
  const end = (toolCallId, isError, exit_code) => callbacks.tool_execution_end({
    toolCallId, isError, result: { content: [{ type: "text", text: "secret" }], structuredContent: { exit_code } },
  });
  begin("early", "bash", { command: "secret" });
  input("edit it");
  await before("edit it");
  const { turn_id } = (await events()).at(-1);
  const args = Object.freeze({ command: "make" });
  assert.equal(begin("a", "bash", args), undefined);
  assert.equal(begin("b", "write", { path: "src/a.rs", content: "secret" }), undefined);
  begin("c", "read", { path: "secret" });
  begin("d", "bash", undefined);
  begin("e", "edit", { path: 7 });
  end("b", false);
  end("a", true, 2);
  for (const id of ["c", "d", "e", "unknown"]) end(id, false);
  await settle();
  // Shutdown waits for what is still on its way.
  await callbacks.session_shutdown({ reason: "quit" });
  begin("late", "bash", { command: "secret" });
  const sent = (await events()).slice(from).filter((e) => e.tool_name);
  const seen = sent.map((e) => [e.tool_use_id, e.hook_event_name, e.tool_name, e.tool_input, e.exit_code]);
  assert.deepEqual(seen.sort(), [
    ["a", "PostToolUseFailure", "bash", { command: "make" }, 2],
    ["a", "PreToolUse", "bash", { command: "make" }, undefined],
    ["b", "PostToolUse", "write", { path: "src/a.rs" }, undefined],
  ]);
  assert.ok(sent.every((e) => e.turn_id === turn_id && e.origin === "interactive"));
  // The session file and the tool calls travel together. Only prompts and replies use the path.
  assert.ok(sent.every((e) => e.transcript_path === file));
  assert.doesNotMatch(await readFile(log, "utf8"), /secret|thinking|skip|old result|private|robot|left behind/);
});
