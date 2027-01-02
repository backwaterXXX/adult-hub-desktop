#!/usr/bin/env python3
"""Every third-party action has to be pinned to a full commit SHA.

A pinned `uses:` ref is the supply-chain root of the publication path, and
GitHub resolves it as an exact commit object: a SHA with the wrong number of
characters is simply unresolvable, and the runner dies in "Prepare all required
actions". That is how desktop-v0.2.112 failed on its tag run -- an
`actions/download-artifact` pin of 38 hex characters instead of 40, two
characters dropped from the middle of the string.

Branch runs never notice: on `pull_request` and on a `main` push every job that
uses these actions is `skipped`, because publication is gated on a tag ref. So
the check lives with the other synthetic gate tests, the one job that every
publication has to wait for.
"""

import glob
import os
import re
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.join(_HERE, os.pardir, os.pardir)
WORKFLOW_DIR = os.path.join(REPO, ".github", "workflows")

LINE = re.compile(r"^\s*(?:-\s+)?uses:\s*([^\s#]+)(?:\s*#\s*(\S+))?\s*$")
FULL_SHA = re.compile(r"^[0-9a-f]{40}$")
REF = re.compile(r"^([^@\s]+)@([^@\s]+)$")
LOCAL_OR_CONTAINER = ("./", "docker://", "oci://")


def workflow_files():
    if os.path.isdir(WORKFLOW_DIR):
        found = sorted(glob.glob(os.path.join(WORKFLOW_DIR, "*.y*ml")))
        if found:
            return found
    # testguard stages the workflows flat, next to this file.
    return sorted(glob.glob(os.path.join(_HERE, "desktop.yml")))


def pinned_actions(files):
    for path in files:
        with open(path, encoding="utf-8") as handle:
            for number, line in enumerate(handle, start=1):
                match = LINE.match(line)
                if match is None:
                    continue
                ref, comment = match.groups()
                if ref.startswith(LOCAL_OR_CONTAINER):
                    continue
                yield os.path.basename(path), number, ref, comment


@unittest.skipUnless(workflow_files(), "no workflow file was staged or found in the repository")
class TestActionPins(unittest.TestCase):
    def test_every_action_is_pinned_to_a_full_sha(self):
        problems = []
        checked = 0
        for name, number, ref, comment in pinned_actions(workflow_files()):
            checked += 1
            match = REF.match(ref)
            if match is None:
                problems.append(f"{name}:{number} nie jest pinned SHA: {ref}")
                continue
            owner_repo, sha = match.groups()
            if len(sha) != 40 or not FULL_SHA.match(sha):
                problems.append(
                    f"{name}:{number} {owner_repo}@{sha} - {len(sha)} znak(ow), "
                    "GitHub rozwiaze tylko pelny SHA-1 (40)"
                )
            if comment is None:
                problems.append(f"{name}:{number} {owner_repo} brak komentarza z wersja")
        self.assertGreater(checked, 0, "zero pinowanych akcji - test nic nie pilnuje")
        self.assertEqual(
            problems, [], "piny, ktorych GitHub nie rozwiaze (padna dopiero na tagu):\n  "
            + "\n  ".join(problems)
        )

    def test_one_action_never_has_two_pins(self):
        seen = {}
        for name, number, ref, _ in pinned_actions(workflow_files()):
            match = REF.match(ref)
            if match is None:
                continue
            seen.setdefault(match.group(1), []).append((name, number, match.group(2)))
        mixed = {n: r for n, r in seen.items() if len({sha for _, _, sha in r}) > 1}
        self.assertEqual(
            mixed, {}, "ta sama akcja przypieta do dwoch commitow:\n  " + "\n  ".join(
                f"{n}: " + ", ".join(f"{f}:{num}={sha[:12]}" for f, num, sha in sorted(refs))
                for n, refs in sorted(mixed.items())
            )
        )


if __name__ == "__main__":
    unittest.main()
