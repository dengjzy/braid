"""Regression tests for source archives. No devices or network are needed."""
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from bundle import release, relink


class SourceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.output = Path(temp.name) / "artifacts"
        self.root = Path(temp.name) / "repo"
        self.root.mkdir()
        self.git("init", "-q")
        for name in relink.REQUIRED:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            if name in ("vendor/easytier/LICENSE", "vendor/easytier-rpc-build/LICENSE"):
                path.symlink_to("../LICENSE")
            else:
                path.write_text("fixture")
        (self.root / "bundle/desktop.py").chmod(0o755)
        (self.root / ".gitignore").write_text("private-data\n")
        (self.root / "private-data").write_text("untracked")
        self.git("add", ".")
        self.git("commit", "-qm", "fixture")
        self.rev = self.git("rev-parse", "HEAD")
        for module in (release, relink):
            override = patch.object(module, "ROOT", self.root)
            override.start()
            self.addCleanup(override.stop)

    def git(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        return subprocess.check_output(["git", "-c", "user.email=test@users.noreply.github.com",
                                        "-c", "user.name=Test", *args],
                                       cwd=self.root, env=env, text=True).strip()

    def test_exact_snapshot_and_idempotent_export(self):
        archive = relink.export(self.output, self.rev)
        self.assertEqual(archive, relink.export(self.output, self.rev))
        self.assertIn(archive.name, release.source_note(self.rev))
        prefix = relink.stem(self.rev) + "/"
        with tarfile.open(archive) as tar:
            self.assertTrue(tar.getmember(prefix + "vendor/easytier/LICENSE").issym())
            self.assertTrue(tar.getmember(prefix + "bundle/desktop.py").mode & 0o111)
            self.assertNotIn(prefix + "private-data", tar.getnames())
        archive.write_bytes(b"different archive")
        with self.assertRaisesRegex(SystemExit, "different contents"):
            relink.export(self.output, self.rev)
        self.assertEqual(archive.read_bytes(), b"different archive")

    def test_dirty_checkout_and_missing_license_block_export(self):
        (self.root / "licenses/LGPL-3.0.txt").unlink()
        with self.assertRaisesRegex(SystemExit, "revision changed"):
            relink.export(self.output, self.rev)
        self.git("commit", "-qam", "remove license")
        with self.assertRaisesRegex(SystemExit, "Missing required"):
            relink.export(self.output, self.git("rev-parse", "HEAD"))
        self.assertFalse(list(self.output.glob("*.tar.gz")))

    def test_export_ignore_cannot_silently_omit_sources(self):
        (self.root / ".gitattributes").write_text("vendor/easytier/src/lib.rs export-ignore\n")
        self.git("add", ".")
        self.git("commit", "-qm", "hide source")
        with self.assertRaisesRegex(SystemExit, "Incomplete"):
            relink.export(self.output, self.git("rev-parse", "HEAD"))

    def test_probe_stops_on_source_drift(self):
        f = self.root / "vendor/easytier/src/common/constants.rs"
        f.parent.mkdir(parents=True)
        f.write_text('pub const EASYTIER_VERSION: &str = git_version::git_version!(fallback = "a");')
        relink.modify_library(self.root, "changed")
        self.assertIn('"changed"', f.read_text())
        with self.assertRaisesRegex(SystemExit, "version probe"):
            relink.modify_library(self.root, "other")


if __name__ == "__main__":
    unittest.main()
