"""Update only Brain's own unpinned installation, using its original package manager."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path

from brain import BrainError
from brain.cli import service

UPSTREAM = "https://github.com/thehumanworks/brain"
FLAKE = "github:thehumanworks/brain"
COMMIT = re.compile(r"[0-9a-f]{40}")


@dataclass(frozen=True)
class Package:
    program: Path
    owner: str
    revision: str = ""
    uv: Path | None = None
    checkout: Path | None = None
    profile: str = ""
    refresh: bool = False


def run(*command: str, timeout: int = 10, **extra: str) -> str:
    env = dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_OPTIONAL_LOCKS="0", **extra)
    # Neither an agent's working directory nor a parent Git hook owns the tool.
    for key in ("GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE",
                "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX"):
        env.pop(key, None)
    try:
        result = subprocess.run(command, cwd=Path.home(), env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        raise BrainError(f"{command[0]} timed out") from exc
    if result.returncode:
        raise BrainError(result.stderr.strip() or f"{command[0]} exited with {result.returncode}")
    return result.stdout.strip()


def latest(timeout: int = 10) -> str:
    ref = run("git", "ls-remote", "--exit-code", UPSTREAM, "refs/heads/main", timeout=timeout)
    revision, _, name = ref.partition("\t")
    if not COMMIT.fullmatch(revision) or name != "refs/heads/main":
        raise BrainError("Cannot identify Brain's main branch")
    return revision


def _brain_input(lock: Path) -> tuple[str, str]:
    """Resolve one direct, unpinned GitHub input. Aliases can differ from node IDs."""
    source = {"type": "github", "owner": "thehumanworks", "repo": "brain"}
    try:
        data = json.loads(lock.read_text())
        nodes = data["nodes"]
        inputs = nodes[data["root"]]["inputs"]
        matches = []
        for name, key in inputs.items():
            if not isinstance(key, str):  # follows another input
                continue
            node = nodes[key]
            if node["original"] not in (source, source | {"ref": "main"}):
                continue
            locked = node["locked"]
            if (all(locked.get(k) == v for k, v in source.items())
                    and COMMIT.fullmatch(locked["rev"]) and re.fullmatch(r"[A-Za-z_][\w'-]*", name)):
                matches.append((name, locked["rev"]))
    except (AttributeError, KeyError, TypeError, ValueError) as exc:
        raise BrainError(f"Cannot read Nix inputs in {lock}") from exc
    if len(matches) != 1:
        raise BrainError("Expected one direct, unpinned github:thehumanworks/brain input in flake.lock.")
    return matches[0]


def update_flake(directory: Path, *, check: bool) -> None:
    """Let Nix update the consumer lock. Never activate a generation or edit flake.nix."""
    root = directory.resolve()
    lock = root / "flake.lock"
    if not (root / "flake.nix").is_file() or not lock.is_file() or lock.is_symlink():
        raise BrainError("Use --flake with a local configuration directory containing flake.nix and flake.lock.")
    name, before = _brain_input(lock)
    # Reject stale declarations (including new pins) before Nix can reconcile
    # unrelated inputs. The consumer's outputs need not evaluate yet.
    run("nix", "flake", "metadata", "--no-update-lock-file", "--json", str(root), timeout=120)
    with tempfile.TemporaryDirectory() as tmp:
        result = Path(tmp) / "preview.lock" if check else lock
        preview = ["--output-lock-file", str(result)] if check else []
        run("nix", "flake", "update", name, "--flake", str(root), "--refresh", *preview, timeout=600)
        updated, after = _brain_input(result)
    if updated != name:
        raise BrainError(f"Brain’s input changed during the update. Inspect {lock}.")
    if before == after:
        print(f"{lock} · {name} already at {before[:8]}")
    else:
        print(f"{'Preview' if check else 'Updated'} {lock} · {name} {before[:8]} → {after[:8]}")
    if not check:
        print("Activate your configuration to use the locked version. Check it with `brain --version`.")


def _nix(program: Path) -> Package:
    managed = Package(program, "Nix configuration")
    if not shutil.which("nix") or str(program).startswith(service.NIX_STORE):
        return managed
    try:
        entries = json.loads(run("nix", "profile", "list", "--json"))["elements"]
    except (BrainError, KeyError, ValueError, TypeError):
        return managed  # Home Manager profiles need not have an imperative manifest
    for name, item in entries.items():
        if (not re.fullmatch(r"[A-Za-z0-9][\w.-]*", name) or not item.get("active")
                or item.get("originalUrl") not in (FLAKE, FLAKE + "/main")
                or str(program.resolve().parent.parent) not in item.get("storePaths", [])):
            continue
        match = re.fullmatch(FLAKE + r"/([0-9a-f]{40})(?:\?.*)?", item.get("url", ""))
        if match:
            return Package(program, "Nix profile", match[1], profile=name)
    return managed


def _matches(source: Path, copy: Path) -> bool:
    """A directory install can lag behind Git even when the checkout is current."""
    def files(root: Path) -> set[Path]:
        return {p.relative_to(root) for p in root.rglob("*")
                if p.suffix in (".py", ".ts", ".typed") and p.is_file()}

    expected = files(source)
    return bool(expected) and expected == files(copy) and all(
        (source / path).read_bytes() == (copy / path).read_bytes() for path in expected)


def _uv(prefix: Path, program: Path | None) -> Package:
    info = tomllib.loads((prefix / "uv-receipt.toml").read_text())["tool"]
    entry, = [e for e in info["entrypoints"] if e["name"] == "brain"]
    executable = Path(entry["install-path"])
    if (not executable.is_absolute() or executable.name != "brain" or
            executable.resolve() != (prefix / "bin" / "brain").resolve() or
            (program is not None and executable.resolve() != program.resolve())):
        raise BrainError("The uv receipt does not own this Brain executable")
    requirement = info["requirements"][0]
    if requirement.get("name") != "brain":
        raise BrainError("Unexpected uv tool receipt")
    url = requirement.get("git", "").removesuffix("?rev=main").removesuffix(".git")
    source = requirement.get("editable") or requirement.get("directory")
    if url == UPSTREAM or source:
        metadata, = prefix.glob("lib/python*/site-packages/brain-*.dist-info/direct_url.json")
        direct = json.loads(metadata.read_text())
    else:
        return Package(executable, "pinned or custom uv source")
    if url == UPSTREAM:
        vcs = direct["vcs_info"]
        if (direct["url"].removesuffix(".git") == UPSTREAM and vcs.get("vcs") == "git"
                and vcs.get("requested_revision", "main") == "main"
                and COMMIT.fullmatch(vcs.get("commit_id", ""))):
            return Package(executable, "uv", vcs["commit_id"], prefix)
    if source:
        root = Path(source).resolve()
        editable = bool(requirement.get("editable"))
        if (direct.get("url") != root.as_uri()
                or direct.get("dir_info", {}).get("editable", False) != editable):
            raise BrainError("The installed package and uv checkout differ. Nothing updated.")
        git = ("git", "-C", str(root))
        if ((root / ".git").exists() and run(*git, "branch", "--show-current") == "main"
                and "origin" in run(*git, "remote").splitlines()
                and run(*git, "config", "--local", "--get", "remote.origin.url").removesuffix(".git")
                in (UPSTREAM, "git@github.com:thehumanworks/brain")):
            refresh = (prefix / ".brain-refresh").is_file() or (
                not editable and not _matches(root / "src/brain", metadata.parents[1] / "brain"))
            return Package(executable, "uv checkout", run(*git, "rev-parse", "HEAD"), prefix, root,
                           refresh=refresh)
    return Package(executable, "pinned or custom uv source")


def launcher() -> Path:
    if str(Path(__file__).resolve()).startswith(service.NIX_STORE):
        return Path(service.own_path())
    return Path(sys.argv[0]).absolute()


def installed(*, bootstrap: bool = False) -> Package:
    prefix = Path(sys.prefix).resolve()
    program = launcher()
    if str(Path(__file__).resolve()).startswith(service.NIX_STORE):
        if not Path(__file__).resolve().is_relative_to(program.resolve().parent.parent):
            return Package(program, "external Nix configuration")
        return _nix(program)
    if (prefix / "uv-receipt.toml").is_file() and prefix.name == "brain":
        return _uv(prefix, program)
    # uvx can bootstrap a persistent uv tool that predates self-update. Never
    # send a transient cache path to an installed watcher or an agent hook.
    if bootstrap and prefix.parent.name.startswith("archive-v") and shutil.which("uv"):
        tool = Path(run("uv", "--no-config", "tool", "dir")) / "brain"
        if (tool / "uv-receipt.toml").is_file():
            persistent = _uv(tool, None)
            if persistent.revision:
                return persistent
        raise BrainError("No unpinned Brain installation found in uv. Index unchanged.")
    return Package(program, "external package manager")


def upgrade(package: Package, target: str) -> None:
    """Called with the watcher paused and the update lock held."""
    if package.profile:
        if _nix(package.program) != package:
            raise BrainError("Nix profile changed. Try again.")
        run("nix", "profile", "upgrade", "--refresh", package.profile, timeout=600)
        current = _nix(package.program)
    elif package.uv:
        if _uv(package.uv, package.program) != package:
            raise BrainError("Brain's uv installation changed. Try again.")
        root = package.checkout
        if root:
            git = ("git", "-C", str(root))
            if run(*git, "status", "--porcelain"):
                raise BrainError("Brain's checkout has local changes. Kept it unchanged.")
            run(*git, "fetch", "--no-tags", "--no-recurse-submodules", "origin", "refs/heads/main",
                timeout=120)
            if run(*git, "rev-parse", "FETCH_HEAD") != target or _uv(package.uv, package.program) != package:
                raise BrainError("Brain's checkout or update target changed. Try again.")
            if run(*git, "merge-base", "HEAD", target) != package.revision:
                raise BrainError("Brain's checkout has independent commits. Kept it unchanged.")
            # If uv fails after the fast-forward, retry even though HEAD now matches.
            (package.uv / ".brain-refresh").touch(mode=0o600)
            run(*git, "merge", "--ff-only", "--no-overwrite-ignore", target)
        run("uv", "--no-config", "tool", "upgrade", "brain", "--reinstall-package", "brain",
            timeout=600, UV_TOOL_DIR=str(package.uv.parent), UV_TOOL_BIN_DIR=str(package.program.parent))
        if root:
            (package.uv / ".brain-refresh").unlink(missing_ok=True)
        current = _uv(package.uv, package.program)
    else:
        raise BrainError("This installation is managed externally")
    if current.revision != target or current.refresh:
        raise BrainError("The installed revision differs from the update target. Run `brain self-update` again.")
