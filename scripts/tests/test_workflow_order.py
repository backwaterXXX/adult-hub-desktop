#!/usr/bin/env python3
"""Regression tests for the publication order in .github/workflows/desktop.yml.

The defect these tests pin down is ordering, not logic: a release used to go
public before anything verified it. Rather than trusting a YAML parser that may
or may not exist on a runner, these checks read the workflow as text and assert
the invariants that keep an unverified manifest away from clients:

* every payload gate runs before the release stops being a draft,
* the release is created as a draft, never directly as public,
* only the job that signs and publishes holds `contents: write`,
* the publication chain cannot be entered without the verification job.
"""

import os
import re
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
# The second location is how an isolated runner stages the workflow next to the test.
WORKFLOW = next(
    (
        path
        for path in (
            os.path.join(_HERE, os.pardir, os.pardir, ".github", "workflows", "desktop.yml"),
            os.path.join(_HERE, "desktop.yml"),
        )
        if os.path.exists(path)
    ),
    "",
)


def job_block(text, job):
    match = re.search(rf"^  {re.escape(job)}:\n(.*?)(?=^  [a-z][a-z0-9-]*:\n|\Z)", text, re.M | re.S)
    if match is None:
        raise AssertionError(f"job {job!r} is not in the workflow")
    return match.group(1)


def step_names(block):
    return re.findall(r"^      - name: (.+)$", block, re.M)


def needs_of(block):
    match = re.search(r"^\s+needs: \[([^]]*)\]", block, re.M)
    return [name.strip() for name in match.group(1).split(",")] if match else []


@unittest.skipUnless(WORKFLOW, "the workflow file was not staged next to this test")
class TestWorkflowOrder(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(WORKFLOW, encoding="utf-8") as handle:
            cls.text = handle.read()
        cls.jobs = re.findall(r"^  ([a-z][a-z0-9-]*):$", cls.text, re.M)

    def test_verification_jobs_exist_and_run_in_order(self):
        for job in ("prepare-release", "verify-release-payload", "release", "verify-release-channel"):
            self.assertIn(job, self.jobs, f"{job} must exist")
        self.assertLess(self.jobs.index("prepare-release"), self.jobs.index("verify-release-payload"))
        self.assertLess(self.jobs.index("verify-release-payload"), self.jobs.index("release"))

    def test_release_waits_for_the_payload_verification(self):
        self.assertIn("verify-release-payload", needs_of(job_block(self.text, "release")))
        self.assertIn("prepare-release", needs_of(job_block(self.text, "release")))

    def test_the_release_is_created_as_a_draft(self):
        block = job_block(self.text, "release")
        self.assertIn("draft: true", block)
        self.assertNotIn("draft: false", block, "the release must not be created public")

    def test_the_draft_gate_runs_before_the_publish_step(self):
        names = step_names(job_block(self.text, "release"))
        self.assertIn("Create draft GitHub Release", names)
        self.assertIn("Gate the draft before anything is public", names)
        self.assertIn("Publish the verified release", names)
        self.assertLess(
            names.index("Create draft GitHub Release"),
            names.index("Gate the draft before anything is public"),
        )
        self.assertLess(
            names.index("Gate the draft before anything is public"),
            names.index("Publish the verified release"),
        )

    def test_only_the_publishing_job_may_write_and_only_it_publishes(self):
        writers = [job for job in self.jobs if "contents: write" in job_block(self.text, job)]
        self.assertEqual(writers, ["release"], "publishing must stay in one job")
        self.assertNotIn("permissions:", job_block(self.text, "verify-release-payload"))
        self.assertNotIn("permissions:", job_block(self.text, "prepare-release"))

    def test_the_verified_digests_gate_the_upload(self):
        block = job_block(self.text, "release")
        self.assertIn("needs.verify-release-payload.outputs.manifest_sha256", block)
        self.assertIn("Refuse to publish unverified bytes", step_names(block))
        self.assertLess(
            step_names(block).index("Refuse to publish unverified bytes"),
            step_names(block).index("Create draft GitHub Release"),
        )

    def test_the_signature_checks_survive_the_reordering(self):
        payload = job_block(self.text, "verify-release-payload")
        channel = job_block(self.text, "verify-release-channel")
        for block in (payload, channel):
            self.assertIn("test_verify_real_generated_manifest_against_embedded_key", block)
            self.assertIn("ADULT_HUB_REQUIRE_REAL_MANIFEST", block)
        self.assertIn("ADULT_HUB_EXPECTED_RELEASE_REPOSITORY", payload)

    def test_manifest_cannot_be_signed_from_a_partial_package_set(self):
        block = job_block(self.text, "prepare-release")
        self.assertIn("ALLOW_PARTIAL_MANIFEST", block)
        self.assertIn("Generate & Sign Manifest", step_names(block))
        self.assertIn("Remove signing key from runner", step_names(block))
        self.assertLess(
            step_names(block).index("Remove signing key from runner"),
            step_names(block).index("Stage the payload for verification"),
        )

    def test_the_staged_payload_is_the_only_publishable_source(self):
        self.assertIn("name: release-staging", job_block(self.text, "prepare-release"))
        self.assertIn("name: release-staging", job_block(self.text, "verify-release-payload"))
        self.assertIn("name: release-staging", job_block(self.text, "release"))

    def test_the_channel_check_still_runs_after_publication(self):
        self.assertIn("release", needs_of(job_block(self.text, "verify-release-channel")))

    def test_the_expected_version_is_a_version_not_a_tag(self):
        # scripts/sign-release.sh writes the bare version into the manifest, so a
        # gate handed refs/tags/desktop-vX.Y.Z fails every release run instead of
        # protecting it. The tag prefix has to be stripped before the comparison.
        for job in ("verify-release-payload", "verify-release-channel"):
            block = job_block(self.text, job)
            self.assertIn("ADULT_HUB_EXPECTED_MANIFEST_VERSION", block, job)
            self.assertNotIn(
                "ADULT_HUB_EXPECTED_MANIFEST_VERSION: ${{ github.ref_name }}",
                block,
                f"{job} gates the version with a tag name",
            )
            self.assertIn('ADULT_HUB_EXPECTED_MANIFEST_VERSION="${TAG_NAME#desktop-v}"', block, job)

    def test_the_gates_have_their_own_synthetic_test_job(self):
        self.assertIn("release-gate-tests", self.jobs)
        self.assertIn("python3 -m unittest discover -s scripts/tests", job_block(self.text, "release-gate-tests"))

    def test_no_job_lost_a_check_it_used_to_have(self):
        # Guard against an edit that silently drops a control while reordering.
        for job in ("lint-and-test", "dependency-audit", "build-linux", "build-windows"):
            self.assertIn(job, self.jobs)
        self.assertIn("cargo test", job_block(self.text, "lint-and-test"))
        self.assertIn("cargo audit", job_block(self.text, "dependency-audit"))


if __name__ == "__main__":
    raise SystemExit(unittest.main())
