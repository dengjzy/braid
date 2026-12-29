"""Check direct production packages and their reviewed notices from staged bytes."""
from collections.abc import Mapping
import hashlib
import json
import re

PACKAGE = "webui/package.json"
REVIEW = "webui/license-review.json"
NOTICES = "webui/licenses/"


def check(files: Mapping[str, bytes]) -> list[tuple[str, str]]:
    """Return redacted diagnostics. No node_modules or network access is needed."""
    try:
        package = json.loads(files[PACKAGE])
        if not isinstance(package.get("dependencies"), dict):
            raise ValueError
    except (KeyError, ValueError, AttributeError):
        return [(PACKAGE, "missing or invalid WebUI dependency manifest")]

    try:
        review = json.loads(files[REVIEW])
        records, digests = review["dependencies"], review["sha256"]
        if not isinstance(records, dict) or not isinstance(digests, dict):
            raise ValueError
        expected = {}
        notices = set()
        for name, item in records.items():
            version, names = item["version"], item["notices"]
            if not isinstance(version, str) or not isinstance(names, list) or not names:
                raise ValueError
            expected[name] = version
            for file in names:
                if not re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9._-]*\.txt", file):
                    raise ValueError
                notices.add(file)
        if notices != digests.keys():
            raise ValueError
    except (KeyError, TypeError, ValueError):
        return [(REVIEW, "missing or inconsistent WebUI license review")]

    issues = []
    if package["dependencies"] != expected:
        issues.append((PACKAGE, "review production dependency changes in " + REVIEW))
    if any(package.get(key) for key in ("optionalDependencies", "peerDependencies",
                                        "bundledDependencies", "bundleDependencies")):
        issues.append((PACKAGE, "review additional dependency groups before bundling"))
    for name in sorted(notices):
        path = NOTICES + name
        data = files.get(path)
        if not data or hashlib.sha256(data).hexdigest() != digests[name]:
            issues.append((path, "missing or changed WebUI license text"))
    return issues
