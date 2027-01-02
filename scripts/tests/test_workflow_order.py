#!/usr/bin/env python3
"""Regression tests for the publication order in .github/workflows/desktop.yml.

The defect these tests pin down is ordering, not logic: a release used to go
public before anything verified it. Rather than trusting a YAML parser that may
or may not exist on a runner, these checks read the workflow as text and assert
the invariants that keep an unverified manifest away from clients:

* every payload gate runs before the release stops being a draft,
* the release is created as a draft, never directly as public,
* only the publishing job holds `contents: write`, and nothing uploads to a
  release that is already live,
* the publication chain cannot be entered without the verification job.
"""

import contextlib
import io
import json
import os
import re
import sys
import tempfile
import textwrap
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

    def test_the_synthetic_gate_tests_block_publication(self):
        # AGENTS.md promises a regressed gate stops a runner from publishing. That
        # is only true while both signing and verification wait for the tests.
        for job in ("prepare-release", "verify-release-payload"):
            self.assertIn(
                "release-gate-tests",
                needs_of(job_block(self.text, job)),
                f"{job} runs without the gate regression tests",
            )

    def test_the_channel_job_can_run_the_cargo_check_it_calls(self):
        # The channel job checks the manifest with the client's own code, which
        # links mpv, fontconfig and winit. Without these steps every published tag
        # went red after the release was already live.
        block = job_block(self.text, "verify-release-channel")
        names = step_names(block)
        for step in ("Install native dependencies", "Setup Rust toolchain", "Cache Cargo dependencies"):
            self.assertIn(step, names, f"verify-release-channel lost {step}")
        cargo = next(index for index, name in enumerate(names) if "Verify the manifest" in name)
        for step in ("Install native dependencies", "Setup Rust toolchain"):
            self.assertLess(names.index(step), cargo, f"{step} must run before cargo test")
        self.assertIn("libmpv-dev", block)
        self.assertIn('toolchain: "1.99.1"', block)

    def test_the_channel_job_compares_the_bytes_clients_fetch(self):
        # /releases/latest answers 200 from an older release, so a status check is
        # not a channel check: both files have to be identical to the tagged ones.
        block = job_block(self.text, "verify-release-channel")
        self.assertNotIn("-o /dev/null", block, "a status code alone proves nothing")
        self.assertIn("cmp latest/adult-hub-update-manifest.json bin/adult-hub-update-manifest.json", block)
        self.assertIn(
            "cmp latest/adult-hub-update-manifest.json.sig bin/adult-hub-update-manifest.json.sig",
            block,
        )
        self.assertIn('LATEST}/adult-hub-update-manifest.json.sig', block)

    def test_a_re_run_never_uploads_onto_a_live_release(self):
        names = step_names(job_block(self.text, "release"))
        self.assertIn("Refuse to rewrite a published release", names)
        self.assertLess(
            names.index("Refuse to rewrite a published release"),
            names.index("Create draft GitHub Release"),
        )
        block = job_block(self.text, "release")
        self.assertIn("releases?per_page=100", block)
        self.assertIn("could not read the release list before uploading", block)
        self.assertIn('if [[ "${existing_draft}" != "True" ]]; then', block)
        self.assertIn("is already public", block)

    def test_the_release_guard_tells_a_draft_from_a_live_release(self):
        # The guard decides whether anything may be uploaded at all, so the script it
        # embeds is run here against synthetic answers: only a draft may continue, and
        # an unreadable state must never look like "nothing published yet".
        block = job_block(self.text, "release")
        guard = block.split("- name: Refuse to rewrite a published release", 1)[1]
        # The workflow indents the block scalar; the runner receives it stripped, so
        # the extracted script is dedented back to what `python3 -` actually parses.
        body = guard.split("<<'PY'\n", 1)[1].split("\n")
        stop = next(i for i, line in enumerate(body) if line.strip() == "PY")
        self.assertLess(stop, 20, "the embedded guard script is implausibly long")
        script = textwrap.dedent("\n".join(body[:stop])) + "\n"
        cases = [
            ("no release at all", [], "none None"),
            ("leftover draft", [{"id": 7, "tag_name": "desktop-v0.2.112", "draft": True}], "7 True"),
            ("live release", [{"id": 9, "tag_name": "desktop-v0.2.112", "draft": False}], "9 False"),
            ("release of another tag", [{"id": 11, "tag_name": "desktop-v0.2.111", "draft": False}], "none None"),
        ]
        for label, payload, expected in cases:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as tmp:
                    path = os.path.join(tmp, "releases.json")
                    with open(path, "w", encoding="utf-8") as handle:
                        json.dump(payload, handle)
                    argv = sys.argv[:]
                    sys.argv = ["-", path, "desktop-v0.2.112"]
                    output = io.StringIO()
                    try:
                        with contextlib.redirect_stdout(output):
                            exec(compile(script, "release guard", "exec"), {})
                    finally:
                        sys.argv = argv
                    self.assertEqual(output.getvalue().strip(), expected)

    def test_the_release_job_regates_the_payload_it_uploads(self):
        names = step_names(job_block(self.text, "release"))
        self.assertIn("Re-check the payload before uploading", names)
        self.assertLess(
            names.index("Re-check the payload before uploading"),
            names.index("Create draft GitHub Release"),
        )
        self.assertIn("release_gate.py payload", job_block(self.text, "release"))

    def test_only_one_tag_is_published_at_a_time(self):
        # Two tags racing for /releases/latest would let the older one win the
        # channel, so publication has to be serial across tags.
        head = self.text[: self.text.index("jobs:")]
        group = re.search(r"^  group: (.+)$", head, re.M)
        self.assertIsNotNone(group, "the workflow needs a concurrency group")
        # A per-ref group lets two tags publish at the same time, and the slower one
        # can hand /releases/latest to the older release.
        self.assertIn("startsWith(github.ref, 'refs/tags/')", group.group(1))
        self.assertIn("'publication'", group.group(1))
        self.assertNotIn("${{ github.workflow }}-${{ github.ref }}", group.group(1))
        self.assertIn(
            "cancel-in-progress: ${{ !startsWith(github.ref, 'refs/tags/') }}", head,
            "a queued publication run must not be cancelled",
        )

    def test_the_signed_payload_survives_a_late_re_run(self):
        # retention-days: 1 expired the exact bytes the release job must publish,
        # so a re-run after review would have had to sign different ones.
        block = job_block(self.text, "prepare-release")
        match = re.search(r"retention-days: (\d+)", block)
        self.assertIsNotNone(match, "the staged payload must declare its retention")
        self.assertGreaterEqual(int(match.group(1)), 7)

    def test_no_job_lost_a_check_it_used_to_have(self):
        # Guard against an edit that silently drops a control while reordering.
        for job in ("lint-and-test", "dependency-audit", "build-linux", "build-windows"):
            self.assertIn(job, self.jobs)
        self.assertIn("cargo test", job_block(self.text, "lint-and-test"))
        self.assertIn("cargo audit", job_block(self.text, "dependency-audit"))


if __name__ == "__main__":
    raise SystemExit(unittest.main())
