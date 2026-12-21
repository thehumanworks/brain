// Exercise the installed extension's callbacks, stdin protocol and actual child process.
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extension, cwd] = process.argv.slice(2);
const { default: setup } = await import(pathToFileURL(extension));
const handlers = {};
setup({ on: (name, handler) => { handlers[name] = handler; } });
const context = (mode, branch) => ({
  mode, cwd, sessionManager: { getBranch: () => branch, getSessionId: () => "pi-new" },
});
const start = (reason, mode = "tui", branch = []) =>
  handlers.session_start({ reason }, context(mode, branch));
const submit = (prompt = "invoice webhooks", messageType = "user") =>
  handlers.before_agent_start({ prompt, messageType }, context("tui", []));

for (const reason of ["resume", "reload", "fork"]) {
  start(reason);
  assert.equal(await submit(), undefined);
}
start("startup", "print");
assert.equal(await submit(), undefined);
start("startup", "tui", [{ type: "message" }]);
assert.equal(await submit(), undefined);
start("startup");
assert.equal(await submit("continue"), undefined);
assert.equal(await submit(), undefined);
start("new");
assert.equal(await submit("invoice webhooks", "custom"), undefined);
const responses = await Promise.all([submit(), submit()]);
const [{ message }] = responses.filter(Boolean);
assert.equal(responses.filter(Boolean).length, 1);
assert.equal(message.display, false);
assert.equal(message.customType, "brain-brief");
assert.match(message.content, /show earlier --agent claude --at \d+ -C 0 --no-tools --json/);
assert.doesNotMatch(message.content, /invoice|Private|webhooks/);
