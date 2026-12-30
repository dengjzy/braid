"""Exercise the real hooks against an isolated local repository and bare remote."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import publication

NOREPLY = "12345+tester@users.noreply.github.com"
OTHER = "tester@example.invalid"


class PublicCopyTests(unittest.TestCase):
    def test_zerotier_port_state_stays_local(self):
        for name in ("state/zerotier/udp.port", "state/zerotier/.udp.port.abcdef.tmp"):
            with self.subTest(name=name):
                self.assertEqual(publication.path_issue(name), "local configuration or capture")
        self.assertIsNone(publication.path_issue("crates/braid-zt/src/port.rs"))

    def test_obsolete_release_copy_and_links(self):
        for name, line in [
            ("README.md", "The v0.1.0 downloads have been withdrawn."),
            ("README.zh-CN.md", "上方的 v0.1.0 下载包尚未包含这些改动。"),
            ("docs/UPGRADING.md", "已发布的 v0.1.0 不支持更新。"),
            ("docs/MEMBERSHIP.md", "稳定版 v0.1.0 不支持受管清单。"),
            ("site/index.html", "<small>v0.1.0 / DEVELOPER PREVIEW</small>"),
            ("site/START.md", "# Braid 0.1.0 · Quick start"),
            ("SKILL.md", "The v0.1.0 release predates this command."),
            ("CHANGELOG.md", "## 0.1.0 · First public preview"),
            ("docs/BUILD.md", "https://github.com/dengjzy/braid/releases/download/v0.1.0/pkg.zip"),
        ]:
            with self.subTest(name=name):
                self.assertTrue(list(publication.checks(name, line.encode())))

    def test_keep_examples_and_dependency_versions(self):
        for name, line in [
            ("docs/UPGRADING.md", "--minimum-version 0.1.0"),
            ("docs/CHANNEL_PROFILES.md", "dist/braid-0.1.0-linux-amd64/bin/braid"),
            ("licenses/upstream/README.md", "encoding-utils 0.1.0"),
            ("README.md", "Braid v0.1.1 downloads, v0.1.0-beta.2 SDK"),
            ("site/index.html", "Braid 0.1.01 / preview"),
            ("README.md", "ssh 10.0.1.0"),
        ]:
            with self.subTest(name=name):
                self.assertEqual(list(publication.checks(name, line.encode())), [])


class PublicationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "work"
        self.root.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        self.git("init", "-q", "-b", "main")
        self.git("init", "-q", "--bare", "../bare")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", NOREPLY)
        self.git("config", "core.hooksPath", ".githooks")
        for name in ("LICENSE", "SKILL.md", "site/SKILL.md", "docs/START.md", "site/START.md",
                     "tests/publication.py", "tests/webui_licenses.py",
                     "webui/package.json", "webui/license-review.json"):
            path = self.root / name
            path.parent.mkdir(exist_ok=True)
            shutil.copyfile(publication.ROOT / name, path)
        for name in (".githooks", "webui/licenses"):
            shutil.copytree(publication.ROOT / name, self.root / name)
        self.git("add", ".")
        self.git("commit", "-qm", "initial")

    def git(self, *args, reject=None, input_text=None):
        proc = subprocess.run(["git", *args], cwd=self.root, env=self.env,
                              text=True, capture_output=True, input=input_text)
        if reject:
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(reject, proc.stderr)
            self.assertNotIn(OTHER, proc.stderr)
        else:
            self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_identity_and_staged_content(self):
        self.git("-c", "user.email=" + OTHER, "commit", "--allow-empty", "-m", "test",
                 reject="noreply")
        file = self.root / "identity.key"
        file.write_text("fixture")
        self.git("add", "identity.key")
        file.unlink()
        self.git("commit", "-qm", "test", reject="local configuration")
        self.git("reset", "--quiet")
        (self.root / "LICENSE").write_text("other")
        self.git("add", "LICENSE")
        self.git("commit", "-qm", "test", reject="MIT license")

    def test_push_checks_the_published_snapshot(self):
        self.git("push", "../bare", "main")
        (self.root / "webui/licenses/react.txt").unlink()
        self.git("commit", "-qam", "broken notice", "--no-verify")
        self.git("restore", "--source=HEAD~", "--staged", "--worktree", "webui")
        self.git("push", "../bare", "main", reject="WebUI license")

    def test_push_catches_deleted_file_and_private_author(self):
        (self.root / ".env.local").write_text("fixture")
        self.git("add", ".env.local")
        self.git("-c", "user.email=" + OTHER, "commit", "-qm", "bad", "--no-verify")
        self.git("rm", "-q", ".env.local")
        self.git("commit", "-qm", "remove")
        self.git("push", "../bare", "main", reject="local configuration")
        self.git("push", "../bare", "main", reject="noreply")

    def test_annotated_tag_and_message_attribution(self):
        self.git("-c", "user.email=" + OTHER, "tag", "-a", "bad", "-m", "tag")
        self.git("push", "../bare", "refs/tags/bad", reject="tagger")
        self.git("commit", "--allow-empty", "-qm", f"test\n\nCo-authored-by: Tester <{OTHER}>")
        self.git("push", "../bare", "main", reject="attribution")

    def test_prevent_unrelated_history_even_with_a_clean_tip(self):
        old = self.git("commit-tree", self.git("mktree", input_text=""), "-m", "unrelated")
        tip = self.git("commit-tree", "HEAD^{tree}", "-p", old, "-m", "clean files")
        self.git("push", "../bare", f"{tip}:refs/heads/import", reject="unexpected root")

    def test_private_refs_and_synthetic_token(self):
        self.git("push", "../bare", "main:refs/backup/main", reject="Only branches")
        self.assertEqual(list(publication.push_targets(["(delete) " + "0"*40 + " refs/heads/old a"])), [])
        self.assertTrue(list(publication.checks("config", b"ghp_" + b"x"*40)))


if __name__ == "__main__":
    unittest.main()
