//! Local project identity. Sharing a journal requires a reciprocal worktree registration.
use crate::policy::GIT_WAIT;
use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, open};
use std::{
    env,
    fs::{self, File},
    io::{ErrorKind, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Debug, Eq, PartialEq)]
enum Boundary {
    Directory,
    Git,
    Unverified,
}

/// `cwd` interprets command-line paths, `top` supplies evidence, `root` keys the journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Project {
    pub cwd: PathBuf,
    pub top: PathBuf,
    pub root: PathBuf,
    boundary: Boundary,
}

impl Project {
    pub fn discover(path: &Path) -> Result<Self> {
        let home = env::home_dir().and_then(|p| p.canonicalize().ok());
        let path = match (path.strip_prefix("~"), &home) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => path.to_path_buf(),
        };
        Self::locate(&path, home.as_deref())
    }

    fn locate(path: &Path, home: Option<&Path>) -> Result<Self> {
        let cwd = path
            .canonicalize()
            .context("cannot resolve project directory")?;
        ensure!(cwd.is_dir(), "project directory does not exist");
        ensure!(cwd.to_str().is_some(), "project path must be UTF-8");
        for top in cwd.ancestors() {
            // A dotfiles repository must never absorb unrelated directories below HOME.
            if top != cwd && home.is_some_and(|h| h.starts_with(top)) {
                break;
            }
            let marker = top.join(".git");
            let meta = match fs::symlink_metadata(&marker) {
                Ok(meta) => meta,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let (root, boundary) = if meta.is_dir() {
                (top.to_owned(), Boundary::Git)
            } else if meta.is_file()
                && let Some(main) = worktree_root(&marker)
                && !home.is_some_and(|h| h.starts_with(&main))
            {
                (main, Boundary::Git)
            } else {
                // Includes dangling pointers, submodules, and symlinked .git markers.
                (top.to_owned(), Boundary::Unverified)
            };
            ensure!(root.to_str().is_some(), "project root must be UTF-8");
            return Ok(Self {
                top: top.to_owned(),
                cwd,
                root,
                boundary,
            });
        }
        Ok(Self {
            top: cwd.clone(),
            root: cwd.clone(),
            cwd,
            boundary: Boundary::Directory,
        })
    }

    pub fn key(&self) -> &str {
        self.root.to_str().expect("validated project root")
    }

    /// Revalidate checkout membership before trusting a stored enrollment. Compare
    /// this with the identity under the canonical key. Inodes alone can be reused.
    pub fn identity(&self) -> Result<String> {
        ensure!(
            Self::discover(&self.cwd)? == *self,
            "project boundary changed"
        );
        let root = directory_id(&self.root)?;
        match self.boundary {
            Boundary::Directory => Ok(format!("dir:{root}")),
            Boundary::Git => Ok(format!(
                "git:{root}:{}",
                directory_id(&self.root.join(".git"))?
            )),
            Boundary::Unverified => anyhow::bail!("cannot verify Git checkout registration"),
        }
    }

    pub fn head(&self) -> Option<String> {
        if self.boundary != Boundary::Git || &Self::discover(&self.cwd).ok()? != self {
            return None;
        }
        self.git_head(Command::new("git"))
    }

    fn git_head(&self, mut git: Command) -> Option<String> {
        // Pin both paths. In particular, inherited GIT_DIR / GIT_COMMON_DIR and
        // config overrides from an unrelated Git hook must not redirect this read.
        let mut child = git
            .env_clear()
            .env("PATH", env::var_os("PATH")?)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&self.top)
            .args(["--git-dir=.git", "rev-parse", "--verify", "HEAD"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        // Some harness sandboxes disallow writes to the internal Unix
        // socket a SIGCHLD-based timeout uses. Wait without a signal handler.
        let deadline = std::time::Instant::now() + GIT_WAIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return None,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        // Once Git exits its small output fits in a pipe. A descendant
        // inheriting stdout must not keep a prompt hook blocked on EOF.
        let mut pipe = child.stdout.take()?;
        let flags = rustix::fs::fcntl_getfl(&pipe).ok()?;
        rustix::fs::fcntl_setfl(&pipe, flags | OFlags::NONBLOCK).ok()?;
        let mut bytes = [0; 66];
        let n = pipe.read(&mut bytes).ok()?;
        let out = std::str::from_utf8(&bytes[..n]).ok()?;
        let hash = out.strip_suffix('\n')?;
        (matches!(hash.len(), 40 | 64) && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_owned())
    }
}

/// Compare inodes and ignore device numbers, which can change with a reboot or
/// remount (btrfs, LVM, NFS, containers). Git ignores them for the same reason.
/// Running `git init` in a known directory keeps it. The HEAD check still applies.
pub fn same_identity(stored: &str, current: &str) -> bool {
    // kind:device:inode, then device:inode again for the Git directory
    let old: Vec<_> = stored.split(':').step_by(2).collect();
    let new: Vec<_> = current.split(':').step_by(2).collect();
    old == new || (old[0] == "dir" && new[0] == "git" && old.get(1) == new.get(1))
}

fn directory_id(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir(), "expected a directory without symlinks");
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

/// Git can write either absolute or relative paths, including embedded spaces.
fn pointer(path: &Path, prefix: &str) -> Option<PathBuf> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(open(path, flags, Mode::empty()).ok()?);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut line = String::new();
    file.take(8193).read_to_string(&mut line).ok()?;
    let value = line.strip_prefix(prefix)?.trim_end_matches(['\r', '\n']);
    if line.len() > 8192 || value.is_empty() || value.contains(['\r', '\n']) {
        return None;
    }
    path.parent()?.join(value).canonicalize().ok()
}

fn worktree_root(marker: &Path) -> Option<PathBuf> {
    let target = pointer(marker, "gitdir: ")?;
    let trees = target.parent()?;
    let common = trees.parent()?;
    if trees.file_name()? == "worktrees"
        && common.file_name()? == ".git"
        && pointer(&target.join("commondir"), "")? == common
        && pointer(&target.join("gitdir"), "")? == marker
    {
        return Some(common.parent()?.to_owned());
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, time::Instant};
    use tempfile::tempdir;

    pub(crate) fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(repo)
            .args(["-c", "user.name=test", "-c", "user.email=t@example.org"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    // policy: project.checkout, project.home, project.no-git
    #[test]
    fn home_boundary_and_exact_non_git_paths() -> Result<()> {
        let tmp = tempdir()?;
        let home = tmp.path().canonicalize()?;
        let top = home.join("nested");
        let child = top.join("child");
        fs::create_dir_all(&child)?;
        fs::create_dir(home.join(".git"))?;
        symlink(&child, home.join("link"))?;
        let locate = |p: &Path| Project::locate(p, Some(&home));
        assert_eq!(locate(&home)?.root, home);
        assert_eq!(locate(&top)?.root, top);
        assert_eq!(locate(&home.join("link"))?.root, child);
        fs::create_dir(top.join(".git"))?;
        assert_eq!(locate(&child)?.root, top);
        assert!(locate(&child.join("absent")).is_err());
        Ok(())
    }

    // policy: project.worktrees
    #[test]
    fn stale_or_symlinked_registration_is_not_enrollable() -> Result<()> {
        let tmp = tempdir()?;
        let main = tmp.path().canonicalize()?;
        let target = main.join(".git/worktrees/stale");
        let stale = main.join("stale");
        fs::create_dir_all(&target)?;
        fs::create_dir(&stale)?;
        fs::write(stale.join(".git"), "gitdir: ../.git/worktrees/stale\n")?;
        fs::write(target.join("commondir"), "../..\n")?;
        fs::write(target.join("gitdir"), "../..\n")?;
        let check = || -> Result<()> {
            let other = Project::discover(&stale)?;
            assert_eq!(other.root, stale);
            assert!(other.identity().is_err());
            assert_eq!(other.head(), None);
            Ok(())
        };
        check()?;
        fs::remove_file(target.join("gitdir"))?;
        fs::write(
            main.join("pointer"),
            stale.join(".git").as_os_str().as_encoded_bytes(),
        )?;
        symlink(main.join("pointer"), target.join("gitdir"))?;
        check()?;
        fs::remove_file(stale.join(".git"))?;
        symlink(main.join(".git"), stale.join(".git"))?;
        check()?;
        Ok(())
    }

    #[test]
    fn replacing_a_directory_or_its_git_metadata_changes_identity() -> Result<()> {
        let tmp = tempdir()?;
        let path = tmp.path().join("repo");
        fs::create_dir(&path)?;
        let project = Project::discover(&path)?;
        let old = project.identity()?;
        fs::rename(&path, tmp.path().join("previous"))?;
        fs::create_dir(&path)?;
        assert_ne!(old, Project::discover(&path)?.identity()?);
        git(&path, &["init", "-q"]);
        assert!(project.identity().is_err());
        let git_id = Project::discover(&path)?.identity()?;
        fs::rename(path.join(".git"), path.join(".git-old"))?;
        git(&path, &["init", "-q"]);
        assert_ne!(git_id, Project::discover(&path)?.identity()?);
        Ok(())
    }

    // policy: wait.bounded
    #[test]
    fn head_is_local_even_inside_a_foreign_git_hook() -> Result<()> {
        let tmp = tempdir()?;
        let other = tmp.path().join("foreign");
        fs::create_dir(&other)?;
        for (repo, msg) in [(tmp.path(), "local"), (other.as_path(), "elsewhere")] {
            git(repo, &["init", "-q"]);
            git(repo, &["commit", "--allow-empty", "-qm", msg]);
        }
        let p = Project::discover(tmp.path())?;
        let local = git(tmp.path(), &["rev-parse", "HEAD"]);
        let mut inherited = Command::new("git");
        inherited
            .env("GIT_WORK_TREE", &other)
            .env("GIT_DIR", other.join(".git"))
            .env("GIT_COMMON_DIR", other.join(".git"))
            .env("GIT_OBJECT_DIRECTORY", other.join(".git/objects"));
        assert_eq!(p.git_head(inherited), Some(local));
        let nested = tmp.path().join("uninitialized");
        fs::create_dir_all(nested.join(".git"))?;
        assert_eq!(Project::discover(&nested)?.head(), None);
        let mut slow = Command::new("sh");
        slow.args(["-c", "exec sleep 5"]);
        let start = Instant::now();
        assert_eq!(p.git_head(slow), None);
        assert!(start.elapsed() < Duration::from_secs(3));
        Ok(())
    }

    // policy: project.no-merge
    #[test]
    fn a_shared_name_remote_or_parent_does_not_merge_projects() -> Result<()> {
        let tmp = tempdir()?;
        let mut keys = std::collections::HashSet::new();
        for parent in ["", "one", "one/two"] {
            let path = tmp.path().join(parent).join("app");
            fs::create_dir_all(&path)?;
            git(&path, &["init", "-q"]);
            git(
                &path,
                &["remote", "add", "origin", "https://example.org/app"],
            );
            assert!(keys.insert(Project::discover(&path)?.key().to_owned()));
        }
        Ok(())
    }
}
