"""Offline CLI coverage for developer and release notice checks."""
import contextlib
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from bundle import dependencies, notices


class NoticeTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.crate = self.root / "crate"
        self.crate.mkdir()
        self.pkg = dict(name="example", version="1.2.3", license="MIT",
                        source="registry+https://github.com/rust-lang/crates.io-index",
                        manifest_path=str(self.crate / "Cargo.toml"))
        self.packages = [self.pkg]
        self.options = ["--profile", "cloud", "--target", "test-target"]
        self.notices = self.root / "notices.txt"

    def cli(self, *extra):
        def cargo(command, **kwargs):
            self.assertIn("--locked", command)
            self.assertIn("--offline", command)
            self.assertEqual(kwargs.get("stderr"), subprocess.PIPE)
            if command[1] == "tree":
                return "example v1.2.3|MIT\n"
            self.assertEqual(command[1], "metadata")
            return json.dumps({"packages": self.packages})

        with patch.object(subprocess, "check_output", side_effect=cargo), \
                contextlib.redirect_stdout(io.StringIO()) as out, \
                contextlib.redirect_stderr(io.StringIO()) as err:
            dependencies.main(self.options + list(extra))
        return out.getvalue(), err.getvalue()

    def test_preview_preserves_manual_review_and_strict_fails_closed(self):
        out, _ = self.cli()
        self.assertIn("example\t1.2.3\tMIT", out)
        out, err = self.cli("--notices", str(self.notices))
        self.assertIn("MANUAL REVIEW\nexample 1.2.3", self.notices.read_text())
        self.assertEqual(out, "")
        self.assertIn("1 requiring manual review", err)
        preview = self.notices.read_bytes()
        inventory = self.root / "inventory.tsv"
        with self.assertRaisesRegex(SystemExit, "example 1.2.3") as error:
            self.cli("--strict", "--notices", str(self.notices), "--output", str(inventory))
        self.assertNotIn(str(self.root), str(error.exception))
        self.assertEqual(self.notices.read_bytes(), preview)
        self.assertFalse(inventory.exists())

    def test_strict_accepts_complete_materials(self):
        (self.crate / "LICENSE").write_text("terms")
        out, err = self.cli("--strict")
        self.assertEqual(out, "")
        self.assertIn("0 requiring manual review", err)
        self.cli("--strict", "--notices", str(self.notices))
        self.assertIn("terms", self.notices.read_text())

    def test_strict_rejects_empty_inventory(self):
        with self.assertRaisesRegex(SystemExit, "Empty runtime"):
            notices.render("", self.packages, "test-target", "cloud", strict=True)

    def test_strict_rejects_broken_metadata_or_unreadable_documents(self):
        self.packages.clear()
        with self.assertRaisesRegex(SystemExit, "ambiguous Cargo metadata"):
            self.cli("--strict")
        self.packages.extend([self.pkg, self.pkg])
        with self.assertRaisesRegex(SystemExit, "ambiguous Cargo metadata"):
            self.cli("--strict")
        self.packages = [dict(self.pkg, source=None)]
        with self.assertRaisesRegex(SystemExit, "missing notice material"):
            self.cli("--strict")
        self.packages = [dict(self.pkg, license="Apache-2.0")]
        with self.assertRaisesRegex(SystemExit, "license declaration differs"):
            self.cli("--strict")
        self.packages = [self.pkg]
        (self.crate / "LICENSE").write_bytes(b"\x00private")
        with self.assertRaisesRegex(SystemExit, "unreadable notice material") as error:
            self.cli("--strict")
        self.assertNotIn("private", str(error.exception))

    def test_nested_license_cannot_hide_missing_declared_license(self):
        self.pkg["license_file"] = "LICENSE"
        (self.crate / "NOTICE").write_text("other notice")
        with self.assertRaisesRegex(SystemExit, "missing declared license"):
            self.cli("--strict")

    def test_notice_alone_does_not_supply_license_terms(self):
        (self.crate / "NOTICE").write_text("attribution")
        with self.assertRaisesRegex(SystemExit, "without a license file"):
            self.cli("--strict")

    def test_registry_supplements_preserve_attributions_and_require_an_exact_match(self):
        (self.crate / "COPYRIGHT").write_text("attribution")
        terms = self.root / "terms.txt"
        terms.write_text("reviewed license")
        supplements = {"example 1.2.3": [("upstream", terms)]}
        with patch.object(notices, "supplements", return_value=supplements):
            self.cli("--strict", "--notices", str(self.notices))
            result = self.notices.read_text()
            self.assertIn("attribution", result)
            self.assertIn("reviewed license", result)
            self.packages = [dict(self.pkg, source=None)]
            with self.assertRaisesRegex(SystemExit, "without a license file"):
                self.cli("--strict")
            self.packages = [self.pkg]
            supplements["example 1.2.4"] = supplements.pop("example 1.2.3")
            with self.assertRaisesRegex(SystemExit, "without a license file"):
                self.cli("--strict")

    def test_all_reviewed_files_are_required(self):
        package = dict(self.pkg, name="webpki", version="0.22.4", license=None, license_file="LICENSE")
        inventory = dependencies.inventory(["webpki v0.22.4|"], "cloud", "test-target")
        (self.crate / "LICENSE").write_text("first license")
        with self.assertRaisesRegex(SystemExit, "webpki 0.22.4 .*missing declared license"):
            notices.render(inventory, [package], "test-target", "cloud", strict=True)
        other = self.crate / "third-party/chromium/LICENSE"
        other.parent.mkdir(parents=True)
        other.write_text("second license")
        result = notices.render(inventory, [package], "test-target", "cloud", strict=True)
        self.assertIn("second license", result)

    def test_cargo_errors_hide_paths(self):
        with patch.object(subprocess, "check_output",
                          side_effect=subprocess.CalledProcessError(1, [str(self.root)])):
            with self.assertRaisesRegex(SystemExit, "offline") as error:
                dependencies.main(self.options + ["--strict"])
            self.assertNotIn(str(self.root), str(error.exception))

    def test_supplement_tampering_is_fatal(self):
        folder = self.root / "licenses/upstream"
        folder.mkdir(parents=True)
        (folder / "notice.txt").write_text("modified")
        record = {"example 1.2.3": [{"file": "upstream/notice.txt", "sha256": "a" * 64,
                                     "source": "https://example.org"}]}
        (folder / "sources.json").write_text(json.dumps(record))
        with patch.object(notices, "ROOT", self.root):
            with self.assertRaisesRegex(SystemExit, "checksum mismatch for example 1.2.3"):
                self.cli("--strict")


if __name__ == "__main__":
    unittest.main()
