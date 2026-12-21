"""Local project identity shared by briefs, searches and agent state."""

import os
import sqlite3
from pathlib import Path


def checkout_env() -> dict[str, str]:
    """Keep one caller's Git paths from redirecting reads in another checkout."""
    env = os.environ.copy()
    for key in ("GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_IMPLICIT_WORK_TREE",
                "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_SHALLOW_FILE", "GIT_GRAFT_FILE", "GIT_PREFIX", "GIT_NAMESPACE"):
        env.pop(key, None)
    return env


def _pointer(file: Path, prefix: str = "") -> Path | None:
    """Resolve one of Git's absolute or relative administrative paths."""
    try:
        if file.is_symlink() or not file.is_file():
            return None
        with file.open("rb") as f:
            line = os.fsdecode(f.read(8193)).rstrip("\r\n")
        if len(line) <= 8192 and line.startswith(prefix) and line[len(prefix):]:
            return (file.parent / line[len(prefix):]).resolve(strict=True)
    except (OSError, ValueError):
        pass
    return None


def checkout(path: str | Path) -> tuple[Path, Path]:
    """Nearest checkout and main checkout. Outside Git both are the requested directory."""
    path = Path(path).expanduser().resolve()
    home = Path.home().resolve()
    for top in (path, *path.parents):
        if top != path and (top == home or top in home.parents):
            break
        git = top / ".git"
        if git.is_symlink() or git.is_dir():
            return top, top
        if git.is_file():
            # A worktree and its main checkout must point back to one another.
            # A submodule, separate gitdir or stale pointer is its own boundary.
            target = _pointer(git, "gitdir: ")
            if target and target.parent.name == "worktrees":
                common = target.parent.parent
                if (common.name == ".git" and _pointer(target / "commondir") == common
                        and _pointer(target / "gitdir") == git):
                    return top, common.parent
            return top, top
    return path, path


def project_root(path: str | Path = ".") -> Path:
    """The main Git checkout, or the directory itself outside Git."""
    return checkout(path)[1]


def common_cwd(first: str | None, incoming: str | None) -> str | None:
    """Accumulate evidence for one session. NULL means unknown, '' means conflicting.

    Sessions are the smallest unit we can safely scope. Retain the first reported
    directory only while every other reported location agrees on the project.
    """
    if first is None or first == incoming:
        return incoming
    if incoming is None:
        return first
    if not first or not incoming:
        return ""
    try:
        left, right = Path(first), Path(incoming)
        if (left.is_absolute() and right.is_absolute() and left.is_dir() and right.is_dir()
                and project_root(left) == project_root(right)):
            return first
    except (OSError, ValueError):
        pass
    return ""


def project_cwds(db: sqlite3.Connection, root: Path) -> list[str]:
    """Exact indexed directories belonging to this project. Never infer a move by name."""
    if not root.is_dir():
        return []
    home = Path.home().resolve()
    if root == home or root in home.parents or not (root / ".git").exists():
        return [str(root)]

    # Filter lexically before touching the disk. An indexed cwd might be on an
    # unrelated, unmounted volume. Check each candidate's nearest Git boundary too.
    tops = {str(root)}
    for file in (root / ".git" / "worktrees").glob("*/gitdir"):
        if (git := _pointer(file)) and git.name == ".git":
            tops.add(str(git.parent))
    prefixes = tuple(top + os.sep for top in tops)
    found = []
    for (cwd,) in db.execute("SELECT DISTINCT cwd FROM sessions WHERE cwd IS NOT NULL"):
        if not isinstance(cwd, str) or (cwd not in tops and not cwd.startswith(prefixes)):
            continue
        try:
            directory = Path(cwd)
            if directory.is_dir() and project_root(directory) == root:
                found.append(cwd)
        except (OSError, ValueError):
            continue
    return found
