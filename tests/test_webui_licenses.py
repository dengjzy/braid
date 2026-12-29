"""Tests for staged WebUI dependency and notice changes."""
import json
from pathlib import Path
import unittest

from webui_licenses import PACKAGE, REVIEW, check

ROOT = Path(__file__).resolve().parents[1]


class WebUILicenseTests(unittest.TestCase):
    def setUp(self):
        self.files = {name: (ROOT / name).read_bytes() for name in (PACKAGE, REVIEW)}
        for path in (ROOT / "webui/licenses").glob("*.txt"):
            self.files[path.relative_to(ROOT).as_posix()] = path.read_bytes()

    def test_current_and_development_only_change(self):
        self.assertEqual(check(self.files), [])
        package = json.loads(self.files[PACKAGE])
        package["devDependencies"]["fixture"] = "1.0.0"
        self.assertEqual(check({**self.files, PACKAGE: json.dumps(package).encode()}), [])

    def test_direct_add_remove_and_update(self):
        for action in ("add", "remove", "update"):
            with self.subTest(action=action):
                package = json.loads(self.files[PACKAGE])
                deps = package["dependencies"]
                if action == "remove":
                    del deps["react"]
                else:
                    deps["fixture" if action == "add" else "react"] = "0.0.0-test"
                issues = check({**self.files, PACKAGE: json.dumps(package).encode()})
                self.assertEqual(issues[0][0], PACKAGE)

    def test_missing_or_changed_included_generator_notice(self):
        name = "webui/licenses/qrcodegen.txt"
        self.files.pop(name)
        self.assertEqual(check(self.files)[0][0], name)
        self.files[name] = b"replacement"
        self.assertEqual(check(self.files)[0][0], name)

    def test_incomplete_review_and_malformed_json(self):
        review = json.loads(self.files[REVIEW])
        review["dependencies"]["react"]["notices"] = []
        for content in (b"not json", json.dumps(review).encode()):
            self.assertEqual(check({**self.files, REVIEW: content})[0][0], REVIEW)
        self.files.pop(PACKAGE)
        self.assertEqual(check(self.files)[0][0], PACKAGE)


if __name__ == "__main__":
    unittest.main()
