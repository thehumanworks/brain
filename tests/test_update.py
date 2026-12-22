"""Update policy, a real archive and the boundaries between two CLI versions."""

import io
import json
import os
import subprocess
import sys
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from brain import BrainError, Checkpoints, INDEX_FORMAT, cli, db, index_format
from brain.cli import package, service, update
from test_brain import Fixture, claude, jsonl, legacy_index
from test_project import git

OLD, NEW = "1" * 40, "2" * 40


class UpdateTest(Fixture):
    def setUp(self):
        super().setUp()
        self.program = self.root / "bin" / "brain"
        self.program.parent.mkdir()
        self.program.touch()
        self.app = package.Package(self.program, "uv", OLD, self.root / "tools/brain")
        self.enterContext(patch.dict(os.environ, {"HOME": str(self.root), "PATH": os.environ["PATH"],
                                                 "COPILOT_HOME": str(self.root / "copilot"),
                                                 "XDG_CACHE_HOME": str(self.root / "cache"),
                                                 "XDG_CONFIG_HOME": str(self.root / "cfg")}))
        for name in ("CI", "NO_UPDATE_NOTIFIER", "BRAIN_NO_UPDATE_CHECK", "BRAIN_DB", "UV_OFFLINE"):
            os.environ.pop(name, None)
        self.enterContext(patch.object(package, "launcher", return_value=self.program))
        self.installed = self.enterContext(patch.object(package, "installed", return_value=self.app))
        self.latest = self.enterContext(patch.object(package, "latest", return_value=NEW))
        self.upgrade = self.enterContext(patch.object(package, "upgrade"))
        self.enterContext(patch.object(sys.stderr, "isatty", return_value=True))
        self.output = self.enterContext(redirect_stdout(io.StringIO()))

    def command(self, *args):
        cli.main(["--db", str(self.brain.path), *args])

    def version(self):
        return self.db.execute("PRAGMA user_version").fetchone()[0]

    def test_flake_update_targets_only_the_named_consumer_input(self):
        root = self.root / "home manager"
        root.mkdir()
        lock = root / "flake.lock"
        (root / "flake.nix").touch()
        source = {"type": "github", "owner": "thehumanworks", "repo": "brain"}
        data = {"root": "top", "nodes": {
            "top": {"inputs": {"my-brain": "brain_2", "alias": ["my-brain"]}},
            "brain_2": {"original": source | {"ref": "main"}, "locked": source | {"rev": OLD}},
        }}
        original = json.dumps(data)
        lock.write_text(original)

        def nix(*args, **kwargs):
            if args[2] == "metadata":
                self.assertIn("--no-update-lock-file", args)
                return
            self.assertEqual(args[:7], ("nix", "flake", "update", "my-brain", "--flake",
                                        str(root.resolve()), "--refresh"))
            out = Path(args[8]) if args[7:] else lock
            out.write_text(original.replace(OLD, NEW))

        with patch.object(package, "run", side_effect=nix):
            cli.main(["self-update", "--flake", str(root), "--check"])
            self.assertEqual(lock.read_text(), original)
            self.assertIn("Preview", self.output.getvalue())
            cli.main(["self-update", "--flake", str(root)])
            self.assertEqual(lock.read_text(), original.replace(OLD, NEW))
            cli.main(["self-update", "--flake", str(root)])
            self.assertIn("already at", self.output.getvalue())
        self.installed.assert_not_called()
        self.upgrade.assert_not_called()

    def test_flake_rejects_remote_targets_pins_and_ambiguous_inputs_before_running_nix(self):
        (self.root / "flake.nix").touch()
        lock = self.root / "flake.lock"
        source = {"type": "github", "owner": "thehumanworks", "repo": "brain"}
        with patch.object(package, "run") as run:
            for ref, inputs in [({"ref": "v0.2.0"}, ["brain"]), ({"rev": OLD}, ["brain"]),
                                ({"owner": "fork"}, ["brain"]), ({}, ["brain", "second"])]:
                data = {"root": "root", "nodes": {
                    "root": {"inputs": dict.fromkeys(inputs, "brain")},
                    "brain": {"original": source | ref, "locked": source | {"rev": OLD}},
                }}
                lock.write_text(json.dumps(data))
                with self.assertRaisesRegex(SystemExit, "unpinned"):
                    cli.main(["self-update", "--flake", str(self.root)])
            with self.assertRaisesRegex(SystemExit, "local configuration"):
                cli.main(["self-update", "--flake", package.FLAKE])
            with self.assertRaisesRegex(SystemExit, "--flake"):
                cli.main(["self-update", "--local", "--flake", str(self.root)])
            run.assert_not_called()

    def test_fresh_and_newer_stores_are_never_rebuilt(self):
        missing = self.root / "absent" / "first"
        self.assertIsNone(index_format(missing))
        cli.main(["--db", str(missing), "self-update", "--local"])
        self.assertFalse(missing.parent.exists())
        self.db.execute(f"PRAGMA user_version = {INDEX_FORMAT + 1}")
        self.assertEqual(index_format(self.brain.path), INDEX_FORMAT + 1)
        with self.assertRaisesRegex(SystemExit, "newer"):
            self.command("self-update", "--local")
        self.assertEqual(self.version(), INDEX_FORMAT + 1)
        self.assertFalse(list(self.root.glob("*.v*-*")))

    def test_check_then_one_local_command_preserves_missing_messages_and_tasks(self):
        source = self.write("claude/projects/x/one.jsonl", jsonl(claude("u", "user", "preserve me")))
        self.brain.index()
        legacy_index(self.db, 2)
        source.unlink()
        self.assertEqual(index_format(self.brain.path), 2)
        self.assertEqual(self.brain.verification_counts(), (1, 1))
        journal = Checkpoints(self.root, db=self.brain.path)
        saved = journal.save("a", progress="Here", goal="Verify", next_step="Test")
        self.command("self-update", "--check")
        self.assertEqual(self.version(), 2)
        self.assertIn(f"brain --db {self.brain.path.resolve()} self-update", self.output.getvalue())
        self.assertFalse(update.cache().exists())
        self.assertFalse(list(self.root.glob("*.v2-*")))
        self.upgrade.assert_not_called()
        self.latest.reset_mock()
        self.installed.reset_mock()
        for _ in range(2):
            self.command("self-update", "--local")
        self.latest.assert_not_called()
        self.installed.assert_not_called()
        self.assertEqual(self.version(), db.VERSION)
        self.assertEqual(journal.latest(), [saved])
        self.assertEqual(len(list(self.root.glob("*.v2-*"))), 1)
        self.assertTrue(self.hits("preserve"))
        self.assertEqual(self.brain.verification_counts(), (1, 1))
        self.assertIn("1 unverified", self.output.getvalue())

    def test_auto_update_requires_yes_and_checks_at_most_once_a_day(self):
        legacy_index(self.db, 3)
        with patch("builtins.input", return_value="") as ask:
            update.offer(self.brain.path)
            update.offer(self.brain.path)
            ask.assert_called_once()
        self.assertEqual(self.version(), 3)
        self.upgrade.assert_not_called()
        self.latest.assert_called_once()
        os.utime(update.cache() / "update-check", (0, 0))
        with patch("builtins.input", return_value="YES"), patch.object(update, "apply") as apply, \
                patch.object(os, "execv") as restart:
            update.offer(self.brain.path)
            self.assertTrue(apply.call_args.args[0].replace)
            self.assertTrue(apply.call_args.args[0].migrate)
            restart.assert_called_once()

    def test_auto_offer_can_migrate_offline(self):
        self.latest.side_effect = BrainError("offline")
        legacy_index(self.db, 1)
        with patch("builtins.input", return_value="y"):
            update.offer(self.brain.path)
        self.assertEqual(self.version(), db.VERSION)
        self.upgrade.assert_not_called()

    def test_bootstrap_preview_repeats_the_command_available_to_old_installs(self):
        with patch.object(package, "launcher", return_value=self.root / "cache/bin/brain"):
            cli.main(["self-update", "--check"])
        self.assertIn(f"uvx --isolated git+{package.UPSTREAM} self-update", self.output.getvalue())
        self.upgrade.assert_not_called()

    def test_machine_commands_and_disabled_browser_never_probe(self):
        for flag in ("CODEX_THREAD_ID", "CI", "NO_UPDATE_NOTIFIER", "BRAIN_NO_UPDATE_CHECK"):
            with patch.dict(os.environ, {flag: "1"}):
                update.offer(self.brain.path)
        self.command("list", "--json")
        self.command("recall", "hello", "--json")
        with patch("sys.stdin", io.StringIO("{}")):
            self.command("brief", "--hook")
        self.assertEqual(self.output.getvalue(), "[]\nnull\n")
        self.installed.assert_not_called()
        self.latest.assert_not_called()
        self.assertFalse(update.cache().exists())

    def test_package_replacement_runs_the_installed_program_before_any_migration(self):
        legacy_index(self.db, 3)
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0)) as invoke:
            self.command("self-update")
        self.upgrade.assert_called_once_with(self.app, NEW)
        self.assertEqual(invoke.call_args.args[0], [str(self.program), "--db", str(self.brain.path.resolve()),
                                                  "self-update", "--finish"])
        self.assertEqual(self.version(), 3)
        self.command("self-update", "--finish")
        self.assertEqual(self.version(), db.VERSION)
        self.upgrade.assert_called_once()

    def test_post_install_failure_is_reported_and_local_retry_uses_no_manager(self):
        legacy_index(self.db, 3)
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 1)), \
                self.assertRaisesRegex(SystemExit, "setup failed"):
            self.command("self-update")
        self.assertEqual(self.version(), 3)
        self.command("self-update", "--local")
        self.assertEqual(self.version(), db.VERSION)
        self.upgrade.assert_called_once()

    def test_overlapping_updaters_and_failed_lookups_leave_archive_unchanged(self):
        legacy_index(self.db, 2)
        with update.locked(), self.assertRaisesRegex(SystemExit, "Another Brain"):
            self.command("self-update")
        self.latest.side_effect = BrainError("offline")
        with self.assertRaisesRegex(SystemExit, "offline"):
            self.command("self-update")
        self.upgrade.assert_not_called()
        self.assertEqual(self.version(), 2)
        self.assertFalse(list(self.root.glob("*.v*-*")))

    @patch("brain.cli.service.platform.system", return_value="Linux")
    def test_failed_package_update_restores_only_a_running_watcher(self, _):
        legacy_index(self.db, 2)
        path = service.unit_path()
        path.parent.mkdir(parents=True)
        text = service.systemd_unit([str(self.program), "--db", str(self.brain.path), "watch"],
                                    {"CODEX_HOME": "/path with spaces/%/$x"})
        path.write_text(text)
        self.assertEqual(service.watcher(self.program),
                         {"BRAIN_DB": str(self.brain.path), "CODEX_HOME": "/path with spaces/%/$x"})
        self.assertIsNone(service.watcher(self.root / "unrelated"))
        self.upgrade.side_effect = BrainError("update failed")
        for state, calls in [("active", ["is-active", "stop", "start"]), ("inactive", ["is-active"])]:
            status = subprocess.CompletedProcess([], 0, state + "\n", "")
            with patch.object(service, "systemctl", return_value=status) as systemctl, \
                    self.assertRaisesRegex(SystemExit, "update failed"):
                cli.main(["self-update"])
            self.assertEqual([call.args[0] for call in systemctl.call_args_list], calls)
            self.assertEqual(self.version(), 2)
            self.assertEqual(path.read_text(), text)

    @patch("brain.cli.service.platform.system", return_value="Darwin")
    def test_broken_plist_cannot_block_browsing_or_trigger_a_change(self, _):
        path = service.plist_path()
        path.parent.mkdir(parents=True)
        path.write_bytes(b'<?xml version="1.0"?><plist><broken>')
        update.offer(self.brain.path)
        self.assertEqual(self.output.getvalue(), "")
        with self.assertRaisesRegex(SystemExit, "Cannot read"):
            self.command("self-update")
        self.latest.assert_not_called()
        self.upgrade.assert_not_called()

    @patch("brain.cli.service.platform.system", return_value="Darwin")
    def test_launchd_restores_existing_plist_even_after_interruption(self, _):
        path = service.plist_path()
        path.parent.mkdir(parents=True)
        plist = service.launchd_plist([str(self.program), "watch"], {"BRAIN_DB": str(self.brain.path)})
        path.write_bytes(plist)
        self.upgrade.side_effect = KeyboardInterrupt
        with patch.object(service, "launchd_loaded", side_effect=[True, False]), \
                patch.object(service, "launchd_unload") as unload, patch.object(service, "run") as run, \
                self.assertRaises(SystemExit):
            cli.main(["self-update"])
        unload.assert_called_once()
        run.assert_called_once_with("launchctl", "bootstrap", service.domain(), str(path))
        self.assertEqual(path.read_bytes(), plist)


class PackageTest(Fixture):
    def setUp(self):
        super().setUp()
        self.root = self.root.resolve()
        self.program = self.root / "bin/brain"
        self.prefix = self.root / "tools/brain"
        self.command = self.prefix / "bin/brain"
        self.command.parent.mkdir(parents=True)
        self.command.touch()
        self.program.parent.mkdir()
        self.program.symlink_to(self.command)
        self.metadata = self.prefix / "lib/python3.14/site-packages/brain-0.2.0.dist-info/direct_url.json"
        self.metadata.parent.mkdir(parents=True)
        self.set_revision(OLD)

    def set_revision(self, rev):
        self.metadata.write_text(json.dumps({"url": package.UPSTREAM,
                                             "vcs_info": {"vcs": "git", "commit_id": rev}}))

    def receipt(self, requirement, path=None):
        (self.prefix / "uv-receipt.toml").write_text(
            '[tool]\nrequirements = [{ name = "brain", ' + requirement + ' }]\n'
            'entrypoints = [{name = "brain", install-path = "' + str(path or self.program) + '"}]\n')

    def test_upgrade_is_bound_to_the_receipt_and_observed_revision(self):
        self.receipt(f'git = "{package.UPSTREAM}"')
        app = package._uv(self.prefix, self.program)
        with patch.object(package, "run", side_effect=lambda *args, **kwargs: self.set_revision(NEW)) as run:
            package.upgrade(app, NEW)
        self.assertEqual(run.call_args.args[:5], ("uv", "--no-config", "tool", "upgrade", "brain"))
        self.assertEqual(run.call_args.kwargs["UV_TOOL_DIR"], str(self.prefix.parent))
        self.assertEqual(run.call_args.kwargs["UV_TOOL_BIN_DIR"], str(self.program.parent))
        with patch.object(package, "run") as run, self.assertRaises(BrainError):
            package.upgrade(app, NEW)
        run.assert_not_called()

    def test_pins_and_other_sources_never_switch_to_main_or_pypi(self):
        for source in [f'git = "{package.UPSTREAM}?rev=v0.2.0"', 'git = "https://other/brain"',
                       'specifier = "==0.2.0"']:
            self.receipt(source)
            self.assertFalse(package._uv(self.prefix, self.program).revision)
        self.receipt(f'git = "{package.UPSTREAM}"', self.root / "other/bin/brain")
        with self.assertRaises(BrainError):
            package._uv(self.prefix, self.program)

    def test_edited_checkout_never_fetches_or_changes_branch(self):
        (self.root / ".git").mkdir()
        self.receipt(f'editable = "{self.root}"')
        self.metadata.write_text(json.dumps({"url": self.root.as_uri(), "dir_info": {"editable": True}}))
        answers = ["main", "origin", package.UPSTREAM + ".git", OLD]
        with patch.object(package, "run", side_effect=answers * 2 + [" M README.md"]) as run:
            app = package._uv(self.prefix, self.program)
            self.assertTrue(app.revision)
            with self.assertRaisesRegex(BrainError, "local changes"):
                package.upgrade(app, NEW)
            self.assertFalse(any("fetch" in call.args or "merge" in call.args for call in run.call_args_list))

    def test_copy_can_be_stale_even_when_checkout_matches_main(self):
        (self.root / ".git").mkdir()
        self.receipt(f'directory = "{self.root}"')
        with self.assertRaisesRegex(BrainError, "checkout differ"):
            package._uv(self.prefix, self.program)
        self.metadata.write_text(json.dumps({"url": self.root.as_uri(), "dir_info": {}}))
        source = self.root / "src/brain/cli.py"
        copy = self.metadata.parents[1] / "brain/cli.py"
        for file, text in ((source, "new"), (copy, "old")):
            file.parent.mkdir(parents=True)
            file.write_text(text)
        answers = ["main", "origin", package.UPSTREAM, NEW]
        with patch.object(package, "run", side_effect=answers * 3):
            for expected in (True, False, True):
                app = package._uv(self.prefix, self.program)
                self.assertEqual(app.refresh, expected)
                copy.write_text("new")
                if not expected:
                    source.with_name("added.ts").touch()

    def test_retry_after_uv_failure_at_current_checkout(self):
        # A real fast-forward. Only the package manager call is simulated.
        self.enterContext(patch.dict(os.environ, {"HOME": str(self.root), "GIT_ALLOW_PROTOCOL": "file",
                                                 "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}))
        upstream = self.root.resolve() / "upstream"
        checkout = self.root.resolve() / "checkout"
        upstream.mkdir()
        git(upstream, "init", "-b", "main")
        git(upstream, "config", "user.name", "Fixture")
        git(upstream, "config", "user.email", "fixture@example.org")
        git(upstream, "commit", "--allow-empty", "-m", "old")
        git(self.root, "clone", str(upstream), str(checkout))
        git(checkout, "remote", "set-url", "origin", package.UPSTREAM)
        git(checkout, "config", f"url.{upstream.as_uri()}.insteadOf", package.UPSTREAM)
        git(upstream, "commit", "--allow-empty", "-m", "next")
        target = package.run("git", "-C", str(upstream), "rev-parse", "HEAD")
        self.receipt(f'editable = "{checkout}"')
        self.metadata.write_text(json.dumps({"url": checkout.as_uri(), "dir_info": {"editable": True}}))
        run = package.run
        manager = iter([False, True])

        def once(*args, **kwargs):
            if args[0] != "uv":
                return run(*args, **kwargs)
            if not next(manager):
                raise BrainError("interrupted")
            return ""

        with patch.object(package, "run", side_effect=once):
            app = package._uv(self.prefix, self.program)
            self.assertNotEqual(app.revision, target)
            with self.assertRaisesRegex(BrainError, "interrupted"):
                package.upgrade(app, target)
            stale = package._uv(self.prefix, self.program)
            self.assertTrue(stale.refresh)
            self.assertEqual(stale.revision, target)
            package.upgrade(stale, target)
            self.assertFalse(package._uv(self.prefix, self.program).refresh)

    def test_nix_only_upgrades_the_matching_unpinned_profile_entry(self):
        def profile(rev, url=package.FLAKE):
            return json.dumps({"elements": {"brain": {
                "originalUrl": url, "storePaths": [str(self.prefix)], "active": True,
                "url": f"{package.FLAKE}/{rev}"}}})

        with patch("shutil.which", return_value="nix"), patch.object(
                package, "run", side_effect=[profile(OLD, package.FLAKE + "/v0.2.0"),
                                             profile(OLD), profile(OLD), "", profile(NEW)]) as run:
            self.assertFalse(package._nix(self.program).revision)
            app = package._nix(self.program)
            package.upgrade(app, NEW)
            self.assertEqual(run.call_args_list[-2].args, ("nix", "profile", "upgrade", "--refresh", "brain"))
