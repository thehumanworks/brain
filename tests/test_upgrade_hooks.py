"""Legacy installer settings must not grant permission to change unrelated hooks."""

import hashlib
import json
import os
import shlex
from unittest.mock import patch

from brain.cli import install, package
from test_install import Home, OTHER


class UpgradeHooksTest(Home):
    def setUp(self):
        super().setUp()
        self.program = self.home / "my tools" / "brain"
        self.command = shlex.join([str(self.program), "--db", str(self.home / "other index"),
                                   "brief", "--hook"])
        self.entry = install.hook_entry(self.command)
        self.start = dict(self.entry, matcher=install.LEGACY_MATCHER)
        self.retired = self.home / ".copilot/hooks/brain.json"
        self.saved = self.home / "archive"
        self.enterContext(patch.dict(os.environ, {
            "COPILOT_HOME": str(self.home / ".copilot"), "BRAIN_DB": str(self.saved),
            "XDG_CONFIG_HOME": str(self.home / ".config"), "XDG_CACHE_HOME": str(self.home / ".cache")}))
        self.enterContext(patch.object(package, "launcher", return_value=self.program))

    def test_self_update_preserves_other_commands_trust_and_custom_db_without_an_index(self):
        initial = {"model": "keep", "hooks": {"SessionStart": [OTHER, self.start],
                                              "UserPromptSubmit": [OTHER]}}
        paths = [self.settings, install.codex_hooks()]
        for path in paths:
            self.put(path, json.dumps(initial))
        config = self.put(install.codex_config(), '[features]\nhooks=true\n[hooks.state]\nsaved="keep"\n')
        original = config.read_bytes()
        out, status = self.brain("self-update", "--local", "--check")
        self.assertEqual(status, 0)
        self.assertIn("Claude Code, Codex", out)
        self.assertEqual(json.loads(self.settings.read_text()), initial)
        out, status = self.brain("self-update", "--local")
        self.assertEqual(status, 0)
        self.assertIn("/hooks", out)
        self.assertEqual(config.read_bytes(), original)
        for path in paths:
            self.assertEqual(json.loads(path.read_text()), {
                "model": "keep", "hooks": {"SessionStart": [OTHER, self.entry],
                                           "UserPromptSubmit": [OTHER, self.entry]}})
            os.utime(path, ns=(1, 1))
        self.assertFalse(self.saved.exists())
        self.assertFalse(install.pi_extension().exists())
        self.assertEqual(self.brain("self-update", "--local")[1], 0)
        for path in paths:
            self.assertEqual(path.stat().st_mtime_ns, 1)

    def test_disabled_custom_foreign_or_linked_settings_are_unchanged(self):
        disabled = json.dumps({"hooks": {"SessionStart": [self.start]}})
        codex = self.put(install.codex_hooks(), disabled)
        self.put(install.codex_config(), "[features]\nhooks = false\n")
        for command in [self.command + " | another", "/elsewhere/brain brief --hook",
                        self.command.replace("brief", "brief -n 3")]:
            start = dict(install.hook_entry(command), matcher=install.LEGACY_MATCHER)
            old = json.dumps({"hooks": {"SessionStart": [start]}})
            self.put(self.settings, old)
            self.assertEqual(install.legacy_hooks(self.program, write=True), ())
            self.assertEqual(self.settings.read_text(), old)
        for old in [
            '{"model":"a","model":"b",' + disabled[1:],
            json.dumps({"hooks": {"SessionStart": [self.start]}, "disableAllHooks": True}),
            json.dumps({"hooks": {"SessionStart": [dict(self.start, matcher="custom")]}}),
            json.dumps({"hooks": {"SessionStart": [self.start], "UserPromptSubmit": {}}}),
            json.dumps({"hooks": {"SessionStart": [dict(self.start, custom=True)]}}),
        ]:
            self.put(self.settings, old)
            self.assertEqual(install.legacy_hooks(self.program, write=True), ())
            self.assertEqual(self.settings.read_text(), old)
        self.settings.unlink()
        self.settings.symlink_to(codex)
        self.assertFalse(install.legacy_hooks(self.program, write=True))
        self.assertEqual(codex.read_text(), disabled)
        self.assertTrue(self.settings.is_symlink())

    def test_retire_only_the_old_generated_entry(self):
        owned = {"type": "command", "bash": self.command, "timeoutSec": 5}
        other = [dict(owned, timeoutSec=12), dict(owned, bash="custom command"), "unrecognized"]
        old = {"version": 1, "hooks": {"sessionStart": [*other, owned], "tool": ["leave"]}}
        self.put(self.retired, json.dumps(old))
        self.assertTrue(install.legacy_hooks(self.program, write=True))
        old["hooks"]["sessionStart"] = other
        self.assertEqual(json.loads(self.retired.read_text()), old)
        self.assertFalse(install.legacy_hooks(self.program, write=True))
        self.put(self.retired, json.dumps({"version": 1, "hooks": {"sessionStart": [owned]}}))
        with patch.object(type(self.retired), "read_text", side_effect=[self.retired.read_text(), "edited"]):
            self.assertFalse(install.legacy_hooks(self.program, write=True))
        self.assertTrue(self.retired.is_file())
        self.assertTrue(install.legacy_hooks(self.program, write=True))
        self.assertFalse(self.retired.exists())

    def test_pi_refresh_requires_exact_old_template_and_same_executable(self):
        template = 'const BRAIN = process.env.BRAIN_BIN || "brain";\n'
        digest = hashlib.sha256(template.encode()).hexdigest()
        old = template.replace('"brain"', json.dumps(str(self.program)))
        with patch.object(install, "LEGACY_PI", digest):
            for custom in [old + "// user edits\n", template, old.replace("my tools", "another")]:
                file = self.put(install.pi_extension(), custom)
                self.assertFalse(install.legacy_hooks(self.program, write=True))
                self.assertEqual(file.read_text(), custom)
            self.put(file, old)
            self.assertEqual(install.legacy_hooks(self.program, write=True), ("Pi",))
            self.assertEqual(file.read_text(), install.extension_text(str(self.program)))
            self.assertFalse(install.legacy_hooks(self.program, write=True))

    def test_changed_file_is_never_replaced_by_a_stale_read(self):
        file = self.put(self.settings, "concurrent change")
        other = self.put(file.with_name(file.name + ".brain-new"), "unrelated")
        with self.assertRaises(install.CannotInstall):
            install.write_file(file, "new", expected="old")
        self.assertEqual(file.read_text(), "concurrent change")
        self.assertEqual(other.read_text(), "unrelated")
