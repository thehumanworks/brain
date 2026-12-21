"""Set `brain` up on this machine in one step: the background watcher (`brain.cli.service`), the
first-prompt hooks for Claude Code and Codex and the Pi extension.

Each part can be installed, checked and removed alone. Installing twice changes nothing, and
whatever else an agent's settings hold is left as it is. A settings file that cannot be written,
such as one a Nix store path stands behind, is reported with what to add to it by hand."""

import contextlib
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import sys
import tempfile
import tomllib
from importlib import resources
from pathlib import Path

from brain.cli import service

PARTS = ("service", "claude", "codex", "pi")
# Listen to all starts so a resume or compaction also clears pending state.
EVENTS = ("SessionStart", "UserPromptSubmit")
LEGACY_MATCHER = "^(startup|clear)$"
EXTENSION = "brain-brief.ts"
# The line of the Pi extension that names the command, and what `brain install` puts for the name.
EXTENSION_NAME = '|| "brain";'
EXTENSION_ARGS = 'const ARGS = ["brief", "--hook"];'


class CannotInstall(Exception):
    """A part that could not be set up or removed, with what to do about it."""


# --- Where each agent keeps its settings ---------------------------------------------------------


def claude_dir() -> Path:
    return Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path.home() / ".claude")


def codex_dir() -> Path:
    return Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")


def pi_dir() -> Path:
    return Path(os.environ.get("PI_CODING_AGENT_DIR") or Path.home() / ".pi" / "agent")


def claude_settings() -> Path:
    return claude_dir() / "settings.json"


def codex_hooks() -> Path:
    return codex_dir() / "hooks.json"


def codex_config() -> Path:
    return codex_dir() / "config.toml"


def pi_extension() -> Path:
    return pi_dir() / "extensions" / EXTENSION


def tilde(path: Path) -> str:
    home = str(Path.home())
    text = str(path)
    return "~" + text[len(home):] if text == home or text.startswith(home + "/") else text


# --- The hook, in a settings file of Claude Code's shape, which Codex shares ----------------------


def brain_command(db: Path | None) -> list[str]:
    """`brain` by its full path, with the index it was given: what the service runs, too."""
    return service.watch_command(db)[:-1]


def hook_command(db: Path | None) -> str:
    return shlex.join([*brain_command(db), "brief", "--hook"])


def hook_entry(command: str) -> dict:
    return {"hooks": [{"type": "command", "command": command, "timeout": 5}]}


def hook_snippet(command: str) -> str:
    return json.dumps({"hooks": {event: [hook_entry(command)] for event in EVENTS}}, indent=2)


def words(command: object) -> list[str] | None:
    """A hook's command as the words a shell would run, or None if it is not one command."""
    if not isinstance(command, str):
        return None
    try:
        return shlex.split(command)
    except ValueError:
        return None


def is_brief_hook(command: object) -> bool:
    """Recognize standalone Brain commands, leaving user pipelines and wrappers alone."""
    argv = words(command)
    if not argv or Path(argv[0]).name != "brain":
        return False
    args = argv[3:] if argv[1:2] == ["--db"] else argv[1:]
    if args[:1] != ["brief"] or "--hook" not in args:
        return False
    extras = [a for a in args[1:] if a != "--hook"]
    return not extras or (len(extras) == 2 and extras[0] in ("-n", "--limit") and extras[1].isdecimal())


def resolved(argv: list[str]) -> list[str]:
    """The words with the program as the file it is, so `"$HOME/.local/bin/brain"` and the full
    path of the same file compare equal."""
    program = os.path.expanduser(os.path.expandvars(argv[0]))
    if os.sep not in program:
        program = shutil.which(program) or program
    return [os.path.realpath(program), *argv[1:]]


def same_command(a: str, b: str) -> bool:
    return resolved(words(a) or [a]) == resolved(words(b) or [b])


def read_settings(path: Path) -> tuple[dict, str]:
    """A settings file's contents and its text; an empty one where there is no file."""
    def unique(pairs):
        values = dict(pairs)
        if len(values) != len(pairs):
            raise ValueError("duplicate settings key")
        return values

    try:
        text = path.read_text()
    except FileNotFoundError:
        return {}, ""
    except OSError as e:
        raise CannotInstall(f"cannot read {tilde(path)}: {e.strerror}") from e
    try:
        data = json.loads(text, object_pairs_hook=unique) if text.strip() else {}
    except ValueError as e:
        raise CannotInstall(f"{tilde(path)} is not valid JSON ({e}); it is left as it is") from e
    if not isinstance(data, dict):
        raise CannotInstall(f"{tilde(path)} does not hold a JSON object; it is left as it is")
    return data, text


def brief_hooks(data: dict, event: str) -> list[dict]:
    """The hooks in a settings file that run `brain brief --hook`."""
    hooks = data.get("hooks")
    entries = hooks.get(event) if isinstance(hooks, dict) else None
    if not isinstance(entries, list):
        return []
    return [hook for entry in entries if isinstance(entry, dict) and isinstance(entry.get("hooks"), list)
            for hook in entry["hooks"] if isinstance(hook, dict) and is_brief_hook(hook.get("command"))]


def write_settings(path: Path, data: dict, before: str, command: str | None = None) -> None:
    """Write a settings file in the indentation it had, through a link if it is one, as dotfile
    managers keep them."""
    indent = re.search(r'\n([ \t]+)"', before)
    text = json.dumps(data, indent=indent.group(1) if indent else 2, ensure_ascii=False)
    write_file(path, text + ("\n" if not before or before.endswith("\n") else ""),
               f", add this to it:\n{hook_snippet(command)}" if command else "", expected=before or None)


def write_file(path: Path, text: str, by_hand: str = "", *, expected: str | None = None) -> None:
    target = path.resolve() if path.is_symlink() else path
    try:
        target.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
            temporary = Path(tmp) / "new"
            temporary.touch(mode=0o600)
            temporary.write_text(text)
            if target.exists():
                shutil.copymode(target, temporary)
            if expected is not None and target.read_text() != expected:
                raise CannotInstall(f"{tilde(path)} changed during the update. Left it unchanged.")
            os.replace(temporary, target)
    except OSError as e:
        raise CannotInstall(f"cannot write {tilde(path)} ({e.strerror}). If another tool keeps "
                            f"that file{by_hand or ', change it there'}") from e


def set_hook(path: Path, command: str) -> str:
    """Install both events with a single write. Preserve shared settings and custom timeouts."""
    data, before = read_settings(path)
    hooks = data.setdefault("hooks", {})
    changed = existing = False
    for event in EVENTS:
        entries = hooks.setdefault(event, []) if isinstance(hooks, dict) else None
        if not isinstance(entries, list):
            raise CannotInstall(f"the hooks in {tilde(path)} are not in the shape brain knows; "
                                f"add this to it:\n{hook_snippet(command)}")
        found = brief_hooks(data, event)
        if not found:
            entries.append(hook_entry(command))
            changed = True
            continue
        existing = True
        for hook in found:
            if not same_command(hook["command"], command):
                hook["command"] = command
                changed = True
        for entry in entries:
            if (event == "SessionStart" and isinstance(entry, dict)
                    and entry.get("matcher") == LEGACY_MATCHER and entry.get("hooks")
                    and all(h in found for h in entry["hooks"])):
                del entry["matcher"]
                changed = True
    if not changed:
        return "kept"
    write_settings(path, data, before, command)
    return "updated" if existing else "added"


def remove_hook(path: Path) -> bool:
    """Remove only Brain's commands, including legacy start-only installations."""
    data, before = read_settings(path)
    changed = False
    for event in EVENTS:
        found = brief_hooks(data, event)
        if not found:
            continue
        changed = True
        entries = data["hooks"][event]
        for entry in entries.copy():
            if not isinstance(entry, dict) or not isinstance(entry.get("hooks"), list):
                continue
            kept = [h for h in entry["hooks"] if h not in found]
            if len(kept) != len(entry["hooks"]):
                if kept:
                    entry["hooks"] = kept
                else:
                    entries.remove(entry)
        if not entries:
            del data["hooks"][event]
    if changed:
        if not data["hooks"]:
            del data["hooks"]
        write_settings(path, data, before)
    return changed


def hook_state(path: Path, command: str) -> str:
    data, _ = read_settings(path)
    found = [brief_hooks(data, event) for event in EVENTS]
    if not any(found):
        return "missing"
    if not all(found) or any(not same_command(h["command"], command) for group in found for h in group):
        return "stale"
    return "installed"


# --- Codex: hooks run only with the feature turned on ---------------------------------------------


def codex_hooks_on(path: Path) -> bool:
    try:
        features = tomllib.loads(path.read_text()).get("features")
    except (OSError, tomllib.TOMLDecodeError):
        return False
    return isinstance(features, dict) and features.get("hooks") is True


def with_codex_hooks(text: str) -> str:
    """Codex's config.toml with `hooks = true` under `[features]`, and nothing else changed."""
    lines = text.splitlines()
    header = next((i for i, line in enumerate(lines)
                   if re.fullmatch(r"\s*\[features\]\s*(#.*)?", line)), None)
    if header is None:
        return text + ("" if not text or text.endswith("\n") else "\n") + \
            ("\n" if text.strip() else "") + "[features]\nhooks = true\n"
    end = next((i for i in range(header + 1, len(lines)) if lines[i].lstrip().startswith("[")),
               len(lines))
    setting = next((i for i in range(header + 1, end)
                    if re.match(r"\s*hooks\s*=", lines[i])), None)
    if setting is None:
        lines.insert(header + 1, "hooks = true")
    else:
        lines[setting] = "hooks = true"
    return "\n".join(lines) + "\n"


def enable_codex_hooks(path: Path) -> bool:
    """Turn Codex's hooks on in its config.toml: whether the file had to change. The result is
    read back before it is written, so a config this does not understand is never damaged."""
    if codex_hooks_on(path):
        return False
    by_hand = f"add `hooks = true` under `[features]` in {tilde(path)} for Codex to run hooks"
    try:
        before = path.read_text() if path.exists() else ""
        expected = tomllib.loads(before)
    except (OSError, tomllib.TOMLDecodeError) as e:
        raise CannotInstall(f"cannot read {tilde(path)} ({e}); {by_hand}") from e
    if not isinstance(expected.setdefault("features", {}), dict):
        raise CannotInstall(by_hand)
    expected["features"]["hooks"] = True
    after = with_codex_hooks(before)
    try:
        if tomllib.loads(after) != expected:
            raise CannotInstall(by_hand)
    except tomllib.TOMLDecodeError as e:
        raise CannotInstall(by_hand) from e
    try:
        write_file(path, after)
    except CannotInstall as e:
        raise CannotInstall(f"{e}; {by_hand}") from e
    return True


# --- Pi: an extension, copied with the full path of `brain` in it ---------------------------------


def extension_text(brain: str, db: Path | None = None) -> str:
    source = resources.files("brain").joinpath("integrations", "pi", EXTENSION).read_text()
    if source.count(EXTENSION_NAME) != 1 or source.count(EXTENSION_ARGS) != 1:
        raise CannotInstall("brain's Pi extension is missing the expected command or arguments")
    if db:
        args = ["--db", str(db.resolve()), "brief", "--hook"]
        source = source.replace(EXTENSION_ARGS, f"const ARGS = {json.dumps(args)};")
    return source.replace(EXTENSION_NAME, f"|| {json.dumps(brain)};")


def pi_state(text: str) -> str:
    path = pi_extension()
    if not path.is_symlink() and not path.exists():
        return "missing"
    try:
        return "installed" if not path.is_symlink() and path.read_text() == text else "stale"
    except OSError:
        return "stale"


def install_pi(text: str) -> str:
    """'added', 'updated', or 'kept' when the extension is there as this `brain` writes it. A
    link from an earlier setup by hand is replaced by the file."""
    state = pi_state(text)
    if state == "installed":
        return "kept"
    path = pi_extension()
    if path.is_symlink():
        path.unlink()
    write_file(path, text)
    return "added" if state == "missing" else "updated"


def uninstall_pi() -> bool:
    path = pi_extension()
    if not path.is_symlink() and not path.exists():
        return False
    try:
        path.unlink()
    except OSError as e:
        raise CannotInstall(f"cannot remove {tilde(path)}: {e.strerror}") from e
    return True


# --- Only the exact templates shipped before first-prompt hooks --------------------------------

# SHA-256 of v0.2.0's packaged extension before substituting the executable.
LEGACY_PI = "b56922a7a1b3515144a754d92c1f4c01e6a7aa6f19d8f577acd81ab5f915795c"


def _owned(command: object, program: Path) -> bool:
    args = words(command)
    if not args or args[0] != str(program) or shlex.join(args) != command:
        return False
    return args[1:] == ["brief", "--hook"] or (
        len(args) == 5 and args[1] == "--db" and Path(args[2]).is_absolute()
        and args[3:] == ["brief", "--hook"])


def _legacy(path: Path, program: Path, name: str, write: bool) -> bool:
    if path.is_symlink() or not path.is_file() or not (path.stat().st_mode & 0o222):
        return False
    if name == "Pi":
        before = path.read_text()
        pin = f"|| {json.dumps(str(program))};"
        template = before.replace(pin, EXTENSION_NAME)
        if pin not in before or hashlib.sha256(template.encode()).hexdigest() != LEGACY_PI:
            return False
        if write:
            write_file(path, extension_text(str(program)), expected=before)
        return True

    data, before = read_settings(path)
    hooks = data.get("hooks")
    if not isinstance(hooks, dict):
        return False
    if name == "retired Copilot hook":
        entries = hooks.get("sessionStart")
        if data.get("version") != 1 or not isinstance(entries, list):
            return False
        kept = [entry for entry in entries if not (
            isinstance(entry, dict) and _owned(entry.get("bash"), program) and
            entry == {"type": "command", "bash": entry["bash"], "timeoutSec": 5})]
        if len(kept) == len(entries):
            return False
        if kept:
            hooks["sessionStart"] = kept
        else:
            del hooks["sessionStart"]
        if data == {"version": 1, "hooks": {}}:
            if write:
                if path.read_text() != before:
                    raise CannotInstall(f"{tilde(path)} changed during the update. Left it unchanged.")
                path.unlink()
            return True
    else:
        found = brief_hooks(data, "SessionStart")
        if (len(found) != 1 or data.get("disableAllHooks") or brief_hooks(data, "UserPromptSubmit")
                or (name == "Codex" and not codex_hooks_on(codex_config()))):
            return False
        command = found[0]["command"]
        entry = hook_entry(command)
        old = dict(entry, matcher=LEGACY_MATCHER)
        prompts = hooks.setdefault("UserPromptSubmit", [])
        if not _owned(command, program) or old not in hooks["SessionStart"] or not isinstance(prompts, list):
            return False
        hooks["SessionStart"][hooks["SessionStart"].index(old)] = entry
        prompts.append(entry)
    if write:
        write_settings(path, data, before)
    return True


def legacy_hooks(program: Path, *, write: bool = False) -> tuple[str, ...]:
    """Never install an absent hook or change an agent's enablement or trust settings."""
    if program.name != "brain" or not program.is_absolute():
        return ()
    retired = Path(os.environ.get("COPILOT_HOME") or Path.home() / ".copilot") / "hooks/brain.json"
    changed = []
    for name, path in (("Claude Code", claude_settings()), ("Codex", codex_hooks()),
                       ("Pi", pi_extension()), ("retired Copilot hook", retired)):
        try:
            if _legacy(path, program, name, write):
                changed.append(name)
        except (CannotInstall, OSError, UnicodeError) as exc:
            if write:
                print(f"Skipped {name} ({exc})", file=sys.stderr)
    return tuple(changed)


# --- The commands ---------------------------------------------------------------------------------


def chosen(args) -> tuple[list[str], bool]:
    """The parts asked for, and whether they were named: with none named, all of them."""
    named = [part for part in PARTS if getattr(args, part)]
    return named or list(PARTS), bool(named)


def absent(part: str) -> Path | None:
    """The directory of an agent that is not used here, so its part is left out unless named."""
    directory = {"claude": claude_dir, "codex": codex_dir, "pi": pi_dir}.get(part)
    return directory() if directory and not directory().is_dir() else None


def say(part: str, text: str, failed: bool = False) -> None:
    first, *rest = text.splitlines() or [""]
    out = sys.stderr if failed else sys.stdout
    print(f"{part:8} {first}", file=out)
    for line in rest:
        print(f"{'':8} {line}", file=out)


def quiet(action, *args) -> str:
    """What `brain service` printed, to say under the part's name."""
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        action(*args)
    return out.getvalue().strip().replace(str(Path.home()) + "/", "~/")


VERB = {"added": "added", "updated": "updated", "kept": "already has"}


def install_part(part: str, db: Path | None) -> tuple[bool, str]:
    """Whether anything changed, and what to say."""
    if part == "service":
        return True, quiet(service.install, db)
    if part == "pi":
        change = install_pi(extension_text(brain_command(None)[0], db))
        verb = {"added": "wrote", "updated": "updated", "kept": "already has"}[change]
        return change != "kept", f"{verb} {tilde(pi_extension())}"
    command = hook_command(db)
    if part == "claude":
        change = set_hook(claude_settings(), command)
        return change != "kept", f"{VERB[change]} the first-prompt hooks in {tilde(claude_settings())}"
    change = set_hook(codex_hooks(), command)
    changed = change != "kept"
    text = f"{VERB[change]} the first-prompt hooks in {tilde(codex_hooks())}"
    try:
        if enable_codex_hooks(codex_config()):
            changed = True
            text += f"\nturned hooks on in {tilde(codex_config())}"
    except CannotInstall as e:
        changed = True
        text += f"\n{e}"
    if change != "kept":
        text += "\nCodex runs a new hook only once you trust it: review it with /hooks in Codex"
    return changed, text


def uninstall_part(part: str) -> tuple[bool, str]:
    if part == "service":
        return True, quiet(service.uninstall)
    if part == "pi":
        removed, text = uninstall_pi(), f"removed {tilde(pi_extension())}"
    else:
        path = claude_settings() if part == "claude" else codex_hooks()
        removed, text = remove_hook(path), f"removed the first-prompt hooks from {tilde(path)}"
    return removed, text if removed else "was not installed"


def check_part(part: str, db: Path | None) -> tuple[bool, str]:
    if part == "service":
        path = service.installed_path()
        return (True, f"installed: {tilde(path)}") if path else (False, "not installed")
    if part == "pi":
        state = pi_state(extension_text(brain_command(None)[0], db))
        where = tilde(pi_extension())
    else:
        path = claude_settings() if part == "claude" else codex_hooks()
        state = hook_state(path, hook_command(db))
        where = f"first-prompt hooks in {tilde(path)}"
        if part == "codex" and state == "installed" and not codex_hooks_on(codex_config()):
            return False, f"{where}, but hooks are off in {tilde(codex_config())}"
    return {"installed": (True, f"installed: {where}"),
            "stale": (False, f"out of date: {where} differs from this installation"),
            "missing": (False, f"not installed: no {where}")}[state]


def run(args, action: str) -> None:
    """`brain install`, `brain install --check` and `brain uninstall`: each part on a line of its
    own, and exit status 1 if one of them could not be done or, checking, is not set up. With
    `--quiet`, only what changed and what failed is said, as suits a script that runs it often."""
    parts, named = chosen(args)
    quietly = getattr(args, "quiet", False)
    failed = False
    for part in parts:
        missing = None if named else absent(part)
        if missing and action != "uninstall":
            if not quietly:
                say(part, f"skipped: {tilde(missing)} does not exist (brain install --{part} "
                          "sets it up anyway)")
            continue
        try:
            if action == "check":
                ok, text = check_part(part, args.db)
                failed |= not ok
                changed = True
            elif action == "install":
                changed, text = install_part(part, args.db)
            else:
                changed, text = uninstall_part(part)
        except (CannotInstall, SystemExit) as e:
            failed = True
            say(part, f"failed: {e}", failed=True)
            continue
        if changed or not quietly:
            say(part, text)
    if failed:
        if action == "check":
            print("\nbrain install sets up what is missing")
        sys.exit(1)
