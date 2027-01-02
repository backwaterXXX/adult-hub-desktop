#!/usr/bin/env python3
"""Structural checks for .github/workflows/desktop.yml, parsed as YAML.

`test_workflow_order.py` reads the workflow as text because a runner may not have
a YAML parser; this file adds the checks that are only trustworthy on a real
document (the job graph and the step argument lists). It skips when PyYAML is
missing rather than pretending to have checked anything.
"""

import os
import unittest

try:
    import yaml
except ModuleNotFoundError:  # pragma: no cover - depends on the runner image
    yaml = None

_HERE = os.path.dirname(os.path.abspath(__file__))
CANDIDATES = (
    os.path.join(_HERE, os.pardir, os.pardir, ".github", "workflows", "desktop.yml"),
    os.path.join(_HERE, "desktop.yml"),
)
WORKFLOW = next((path for path in CANDIDATES if os.path.exists(path)), "")


@unittest.skipUnless(yaml is not None, "PyYAML is not installed")
@unittest.skipUnless(WORKFLOW, "the workflow file was not staged next to this test")
class TestWorkflowGraph(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(WORKFLOW, encoding="utf-8") as handle:
            cls.doc = yaml.safe_load(handle)
        cls.jobs = cls.doc["jobs"]

    def steps(self, job):
        return [step.get("name", "") for step in self.jobs[job]["steps"]]

    def test_the_publication_chain_is_ordered_by_needs(self):
        self.assertEqual(self.jobs["prepare-release"]["needs"].count("release-gate-tests"), 1)
        self.assertIn("release-gate-tests", self.jobs["verify-release-payload"]["needs"])
        self.assertEqual(
            sorted(self.jobs["release"]["needs"]),
            ["prepare-release", "verify-release-payload"],
        )
        self.assertEqual(self.jobs["verify-release-channel"]["needs"], ["release"])

    def test_only_the_publishing_job_may_write_contents(self):
        writers = [
            name
            for name, job in self.jobs.items()
            if (job.get("permissions") or {}).get("contents") == "write"
        ]
        self.assertEqual(writers, ["release"])

    def test_the_gates_run_before_the_draft_becomes_public(self):
        names = self.steps("release")
        for step in (
            "Refuse to rewrite a published release",
            "Refuse to publish unverified bytes",
            "Re-check the payload before uploading",
            "Create draft GitHub Release",
            "Gate the draft before anything is public",
        ):
            self.assertIn(step, names)
        order = [names.index(step) for step in (
            "Refuse to rewrite a published release",
            "Re-check the payload before uploading",
            "Create draft GitHub Release",
            "Gate the draft before anything is public",
            "Publish the verified release",
        )]
        self.assertEqual(order, sorted(order), "a gate ran after the release went live")

    def test_the_channel_job_is_a_complete_build_of_the_client_verifier(self):
        names = self.steps("verify-release-channel")
        self.assertIn("Install native dependencies", names)
        self.assertIn("Setup Rust toolchain", names)
        self.assertIn("Cache Cargo dependencies", names)
        self.assertLess(names.index("Setup Rust toolchain"), names.index("Verify the manifest against the embedded key"))

    def test_the_draft_gate_is_called_with_the_manifest_and_the_binary(self):
        step = next(
            step for step in self.jobs["release"]["steps"]
            if step.get("name") == "Gate the draft before anything is public"
        )
        self.assertIn("--require-asset adult-hub-desktop", step["run"])
        self.assertIn("release_gate.py draft-assets", step["run"])

    def test_the_concurrency_group_serializes_tag_publications(self):
        group = self.doc["concurrency"]["group"]
        self.assertNotIn("${{ github.ref }}", group)
        self.assertFalse(self.doc["concurrency"]["cancel-in-progress"].startswith("true"))


if __name__ == "__main__":
    raise SystemExit(unittest.main())
