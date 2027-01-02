#!/usr/bin/env python3
"""Synthetic regression tests for scripts/release_gate.py.

Stdlib only, no network, no real releases: every fixture is written into a
temporary directory, so the failure scenarios that used to reach clients are
reproduced here. `TestPublishOrder` models the release workflow's step order and
asserts the published flag stays false whenever a gate fails.
"""

import contextlib
import hashlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import release_gate

VERSION = "0.2.112"
REPOSITORY = "backwaterXXX/adult-hub-desktop"
MANIFEST_NAME = "adult-hub-update-manifest.json"
SIGNATURE_NAME = f"{MANIFEST_NAME}.sig"
PREFIX = f"https://github.com/{REPOSITORY}/"
REQUIRED = ["windows/exe", "windows/runtime-dll", "linux/deb", "linux/appimage"]
UNLISTED = ["adult-hub-desktop"]
DRAFT_ID = "4242"


def make_entry(platform, package_type, filename, blob, runtime=None):
    entry = {
        "platform": platform,
        "arch": "x86_64",
        "package_type": package_type,
        "url": f"{PREFIX}releases/download/desktop-v{VERSION}/{filename}",
        "sha256": hashlib.sha256(blob).hexdigest(),
        "size_bytes": len(blob),
    }
    if runtime is not None:
        entry["runtime_dll"] = runtime
    return entry


def make_asset(name, size, version=VERSION, repository=REPOSITORY, state="uploaded"):
    return {
        "name": name,
        "state": state,
        "size": size,
        "browser_download_url": (
            f"https://github.com/{repository}/releases/download/desktop-v{version}/{name}"
        ),
    }


class Fixture:
    """A staged bin/ directory plus a manifest that describes it exactly."""

    def __init__(self, directory):
        self.directory = directory
        self.bin_dir = os.path.join(directory, "bin")
        os.makedirs(self.bin_dir)
        self.blobs = {
            "adult-hub-desktop.exe": b"exe" * 40,
            "libmpv-2.dll": b"dll" * 30,
            f"adult-hub-desktop_{VERSION}_amd64.deb": b"deb" * 25,
            "Adult_Hub_Desktop-x86_64.AppImage": b"app" * 20,
            "adult-hub-desktop": b"raw" * 15,
        }
        for name, blob in self.blobs.items():
            self.write_file(name, blob)
        self.signature = b"s" * 64
        runtime = make_entry("windows", "runtime-dll", "libmpv-2.dll", self.blobs["libmpv-2.dll"])
        self.manifest = {
            "schema_version": 1,
            "version": VERSION,
            "release_notes_url": f"{PREFIX}releases/tag/desktop-v{VERSION}",
            "release_notes": "synthetic release",
            "packages": [
                make_entry(
                    "windows",
                    "exe",
                    "adult-hub-desktop.exe",
                    self.blobs["adult-hub-desktop.exe"],
                    runtime,
                ),
                make_entry(
                    "linux",
                    "deb",
                    f"adult-hub-desktop_{VERSION}_amd64.deb",
                    self.blobs[f"adult-hub-desktop_{VERSION}_amd64.deb"],
                ),
                make_entry(
                    "linux",
                    "appimage",
                    "Adult_Hub_Desktop-x86_64.AppImage",
                    self.blobs["Adult_Hub_Desktop-x86_64.AppImage"],
                ),
            ],
        }
        self.write_manifest()

    def write_file(self, name, blob):
        with open(os.path.join(self.bin_dir, name), "wb") as handle:
            handle.write(blob)

    def manifest_path(self):
        return os.path.join(self.bin_dir, MANIFEST_NAME)

    def signature_path(self):
        return f"{self.manifest_path()}.sig"

    def write_manifest(self):
        with open(self.manifest_path(), "w", encoding="utf-8") as handle:
            json.dump(self.manifest, handle, indent=2)
        with open(self.signature_path(), "wb") as handle:
            handle.write(self.signature)

    def package(self, index=0):
        return self.manifest["packages"][index]

    def draft_release(self, state="uploaded"):
        sizes = {name: len(blob) for name, blob in self.blobs.items()}
        with open(self.manifest_path(), "rb") as handle:
            sizes[MANIFEST_NAME] = len(handle.read())
        with open(self.signature_path(), "rb") as handle:
            sizes[SIGNATURE_NAME] = len(handle.read())
        return {
            "id": int(DRAFT_ID),
            "draft": True,
            "prerelease": False,
            "tag_name": f"desktop-v{VERSION}",
            "assets": [
                make_asset(name, size, state=state)
                for name, size in sorted(sizes.items())
            ],
        }

    def run_payload(self, version=VERSION, repository=REPOSITORY):
        argv = [
            "payload",
            "--bin-dir",
            self.bin_dir,
            "--version",
            version,
            "--repository",
            repository,
            "--manifest",
            MANIFEST_NAME,
        ]
        for required in REQUIRED:
            argv += ["--require", required]
        for name in UNLISTED:
            argv += ["--allow-unlisted", name]
        return release_gate.main(argv)

    def asset(self, release, name):
        for entry in release["assets"]:
            if entry["name"] == name:
                return entry
        raise AssertionError(f"fixture draft has no asset {name}")

    def without_asset(self, release, name):
        release["assets"] = [a for a in release["assets"] if a["name"] != name]
        return release

    def run_draft(
        self,
        release=None,
        version=VERSION,
        repository=REPOSITORY,
        expected_id=DRAFT_ID,
        require=("adult-hub-desktop", MANIFEST_NAME, SIGNATURE_NAME),
    ):
        document = self.draft_release() if release is None else release
        path = os.path.join(self.directory, "draft-release.json")
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(document, handle)
        argv = [
            "draft-assets",
            "--release-json",
            path,
            "--manifest",
            self.manifest_path(),
            "--version",
            version,
            "--repository",
            repository,
            "--manifest-name",
            MANIFEST_NAME,
            "--expected-id",
            expected_id,
        ]
        for name in require:
            argv += ["--require-asset", name]
        return release_gate.main(argv)


class GateTestCase(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.mkdtemp(prefix="rel63-")
        self.addCleanup(shutil.rmtree, self.directory, ignore_errors=True)
        self.saved_env = dict(os.environ)
        self.addCleanup(self._restore_env)
        os.environ.pop("ALLOW_PARTIAL_MANIFEST", None)
        self.fixture = Fixture(self.directory)
        self.stderr = io.StringIO()

    def _restore_env(self):
        os.environ.clear()
        os.environ.update(self.saved_env)

    @contextlib.contextmanager
    def capture(self):
        saved_out, saved_err = sys.stdout, sys.stderr
        sys.stdout = io.StringIO()
        sys.stderr = self.stderr = io.StringIO()
        try:
            yield
        finally:
            sys.stdout, sys.stderr = saved_out, saved_err

    def assert_payload_refused(self, needle):
        with self.capture():
            code = self.fixture.run_payload()
        self.assertEqual(code, 1, f"payload gate must refuse: {needle}")
        self.assertIn(needle, self.stderr.getvalue())

    def assert_draft_refused(self, needle, release=None, **kwargs):
        with self.capture():
            code = self.fixture.run_draft(release=release, **kwargs)
        self.assertEqual(code, 1, f"draft gate must refuse: {needle}")
        self.assertIn(needle, self.stderr.getvalue())

    def assert_payload_passes(self):
        with self.capture():
            self.assertEqual(self.fixture.run_payload(), 0)

    def assert_draft_passes(self):
        with self.capture():
            self.assertEqual(self.fixture.run_draft(), 0)


class TestPayloadGate(GateTestCase):
    def test_complete_payload_passes(self):
        self.assert_payload_passes()

    def test_tampered_artifact_is_refused(self):
        self.fixture.write_file("libmpv-2.dll", b"dll" * 29 + b"XX ")
        self.assert_payload_refused("sha256 mismatch")

    def test_size_drift_by_one_byte_is_refused(self):
        self.fixture.package(0)["size_bytes"] += 1
        self.fixture.write_manifest()
        self.assert_payload_refused("size mismatch")

    def test_missing_staged_artifact_is_refused(self):
        os.remove(os.path.join(self.fixture.bin_dir, "Adult_Hub_Desktop-x86_64.AppImage"))
        self.assert_payload_refused("staged file missing")

    def test_manifest_for_another_version_is_refused(self):
        self.fixture.manifest["version"] = "0.2.111"
        self.fixture.write_manifest()
        self.assert_payload_refused("!= tag version")

    def test_stale_manifest_is_refused_for_the_new_tag(self):
        with self.capture():
            code = self.fixture.run_payload(version="0.2.113")
        self.assertEqual(code, 1)
        self.assertIn("!= tag version", self.stderr.getvalue())

    def test_foreign_repository_urls_are_refused(self):
        package = self.fixture.package(0)
        package["url"] = package["url"].replace(REPOSITORY, "someone-else/adult-hub-desktop")
        self.fixture.write_manifest()
        self.assert_payload_refused("url must start with")

    def test_sign_release_default_repository_is_refused(self):
        # scripts/sign-release.sh used to fall back to this hard-coded pair.
        package = self.fixture.package(0)
        package["url"] = (
            "https://github.com/adult-hub/adult-hub-desktop/releases/download/"
            f"desktop-v{VERSION}/adult-hub-desktop.exe"
        )
        self.fixture.write_manifest()
        self.assert_payload_refused("url must start with")

    def test_plain_http_url_is_refused(self):
        package = self.fixture.package(0)
        package["url"] = package["url"].replace("https://", "http://")
        self.fixture.write_manifest()
        self.assert_payload_refused("url must start with")

    def test_untrusted_release_notes_host_is_refused(self):
        self.fixture.manifest["release_notes_url"] = "https://evil.example.com/releases/tag/x"
        self.fixture.write_manifest()
        self.assert_payload_refused("release_notes_url: url must be")

    def test_missing_windows_runtime_is_refused(self):
        del self.fixture.package(0)["runtime_dll"]
        os.remove(os.path.join(self.fixture.bin_dir, "libmpv-2.dll"))
        self.fixture.write_manifest()
        self.assert_payload_refused("missing the required package windows/runtime-dll")

    def test_unaccounted_file_in_bin_dir_is_refused(self):
        self.fixture.write_file("leftover.bin", b"x")
        self.assert_payload_refused("unaccounted files")

    def test_partial_manifest_escape_hatch_is_refused(self):
        os.environ["ALLOW_PARTIAL_MANIFEST"] = "1"
        self.assert_payload_refused("ALLOW_PARTIAL_MANIFEST")

    def test_missing_signature_is_refused(self):
        os.remove(self.fixture.signature_path())
        self.assert_payload_refused("detached signature missing")

    def test_empty_signature_is_refused(self):
        self.fixture.signature = b""
        self.fixture.write_manifest()
        self.assert_payload_refused("signature is empty")

    def test_oversized_signature_is_refused(self):
        self.fixture.signature = b"z" * 4096
        self.fixture.write_manifest()
        self.assert_payload_refused("more than 256")

    def test_unsupported_schema_version_is_refused(self):
        self.fixture.manifest["schema_version"] = 2
        self.fixture.write_manifest()
        self.assert_payload_refused("schema_version")

    def test_non_hex_digest_is_refused(self):
        self.fixture.package(0)["sha256"] = "0" * 63 + "Z"
        self.fixture.write_manifest()
        self.assert_payload_refused("lowercase hex")

    def test_zero_size_entry_is_refused(self):
        self.fixture.package(0)["size_bytes"] = 0
        self.fixture.write_manifest()
        self.assert_payload_refused("positive integer")

    def test_duplicated_package_entry_is_refused(self):
        self.fixture.manifest["packages"].append(dict(self.fixture.package(1)))
        self.fixture.write_manifest()
        self.assert_payload_refused("listed twice")

    def test_empty_packages_list_is_refused(self):
        self.fixture.manifest["packages"] = []
        self.fixture.write_manifest()
        self.assert_payload_refused("no 'packages' list")

    def test_invalid_repository_argument_is_refused(self):
        with self.capture():
            code = self.fixture.run_payload(repository="not-a-repo")
        self.assertEqual(code, 1)
        self.assertIn("owner/name", self.stderr.getvalue())

    def test_directory_in_bin_dir_is_not_reported_as_a_file(self):
        os.makedirs(os.path.join(self.fixture.bin_dir, "subdir"))
        self.assert_payload_passes()


class TestDraftAssetGate(GateTestCase):
    def test_complete_draft_passes(self):
        self.assert_draft_passes()

    def test_missing_asset_is_refused(self):
        release = self.fixture.draft_release()
        release["assets"] = [a for a in release["assets"] if a["name"] != "libmpv-2.dll"]
        self.assert_draft_refused("missing asset libmpv-2.dll", release)

    def test_asset_size_drift_is_refused(self):
        release = self.fixture.draft_release()
        for asset in release["assets"]:
            if asset["name"] == "libmpv-2.dll":
                asset["size"] += 1
        self.assert_draft_refused("size mismatch", release)

    def test_asset_still_uploading_is_refused(self):
        self.assert_draft_refused("not 'uploaded'", self.fixture.draft_release(state="uploader"))

    def test_published_release_is_refused(self):
        release = self.fixture.draft_release()
        release["draft"] = False
        self.assert_draft_refused("must still be a draft", release)

    def test_prerelease_flag_is_refused(self):
        release = self.fixture.draft_release()
        release["prerelease"] = True
        self.assert_draft_refused("prerelease", release)

    def test_wrong_tag_is_refused(self):
        release = self.fixture.draft_release()
        release["tag_name"] = "desktop-v0.0.1"
        self.assert_draft_refused("tag_name", release)

    def test_unexpected_asset_is_refused(self):
        release = self.fixture.draft_release()
        release["assets"].append(make_asset("evil-extra.bin", 3))
        self.assert_draft_refused("unexpected assets", release)

    def test_duplicate_asset_names_are_refused(self):
        release = self.fixture.draft_release()
        release["assets"].append(dict(release["assets"][0]))
        self.assert_draft_refused("two assets named", release)

    def test_foreign_asset_url_is_refused(self):
        release = self.fixture.draft_release()
        for asset in release["assets"]:
            asset["browser_download_url"] = f"https://mirror.example.org/{asset['name']}"
        self.assert_draft_refused("unexpected url", release)

    def test_release_id_mismatch_is_refused(self):
        release = self.fixture.draft_release()
        release["id"] = 9999
        self.assert_draft_refused("created release id", release)

    def test_missing_asset_size_is_refused(self):
        release = self.fixture.draft_release()
        for asset in release["assets"]:
            del asset["size"]
        self.assert_draft_refused("size mismatch", release)

    def test_other_repository_urls_are_refused(self):
        release = self.fixture.draft_release()
        for asset in release["assets"]:
            asset["browser_download_url"] = asset["browser_download_url"].replace(
                REPOSITORY, "someone-else/adult-hub-desktop"
            )
        self.assert_draft_refused("unexpected url", release)


    def test_missing_manifest_asset_is_refused(self):
        # The updater fetches the manifest itself: a draft without it must not go
        # public, even though every package asset is present and correct.
        release = self.fixture.draft_release()
        self.fixture.without_asset(release, MANIFEST_NAME)
        self.assert_draft_refused("missing required asset adult-hub-update-manifest.json", release)

    def test_missing_signature_asset_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.without_asset(release, SIGNATURE_NAME)
        self.assert_draft_refused("missing required asset adult-hub-update-manifest.json.sig", release)

    def test_missing_required_binary_asset_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.without_asset(release, "adult-hub-desktop")
        self.assert_draft_refused("missing required asset adult-hub-desktop", release)

    def test_manifest_asset_still_uploading_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.asset(release, MANIFEST_NAME)["state"] = "uploader"
        self.assert_draft_refused("not 'uploaded'", release)

    def test_signature_asset_still_uploading_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.asset(release, SIGNATURE_NAME)["state"] = "open"
        self.assert_draft_refused("not 'uploaded'", release)

    def test_manifest_asset_size_drift_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.asset(release, MANIFEST_NAME)["size"] += 1
        self.assert_draft_refused("size mismatch", release)

    def test_signature_asset_size_drift_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.asset(release, SIGNATURE_NAME)["size"] = 0
        self.assert_draft_refused("size mismatch", release)

    def test_required_binary_size_drift_is_refused(self):
        release = self.fixture.draft_release()
        self.fixture.asset(release, "adult-hub-desktop")["size"] -= 1
        self.assert_draft_refused("size mismatch", release)

    def test_required_asset_from_another_tag_is_refused(self):
        release = self.fixture.draft_release()
        asset = self.fixture.asset(release, SIGNATURE_NAME)
        asset["browser_download_url"] = asset["browser_download_url"].replace(
            f"desktop-v{VERSION}", "desktop-v0.2.111"
        )
        self.assert_draft_refused("unexpected url", release)

    def test_manifest_entry_from_another_tag_is_refused(self):
        # The entry url and the draft asset url must be the same release path, not
        # merely both on github.com: /releases/download is served forever.
        release = self.fixture.draft_release()
        asset = self.fixture.asset(release, "libmpv-2.dll")
        asset["browser_download_url"] = asset["browser_download_url"].replace(
            f"desktop-v{VERSION}", "desktop-v0.2.111"
        )
        self.assert_draft_refused("unexpected url", release)

    def test_required_asset_without_a_staged_file_is_refused(self):
        # A name the workflow demands but bin/ never received cannot be compared,
        # so the gate has to say so instead of waving the draft through.
        release = self.fixture.draft_release()
        os.remove(os.path.join(self.fixture.bin_dir, "adult-hub-desktop"))
        self.assert_draft_refused(
            "has no staged file to compare against", release, require=["adult-hub-desktop"]
        )

    def test_unusable_required_asset_name_is_refused(self):
        release = self.fixture.draft_release()
        self.assert_draft_refused(
            "not a usable file name", release, require=["../escape"]
        )


class TestPublishOrder(GateTestCase):
    """Models desktop.yml: nothing may become public before both gates pass."""

    def run_pipeline(self, mutate=None, draft_release=None):
        if mutate is not None:
            mutate(self.fixture)
        steps = []
        published = False
        with self.capture():
            steps.append(("payload-gate", self.fixture.run_payload()))
            if steps[-1][1] == 0:
                steps.append(("draft-asset-gate", self.fixture.run_draft(release=draft_release)))
                if steps[-1][1] == 0:
                    published = True
        return published, [name for name, _ in steps]

    def test_both_gates_run_before_the_release_is_live(self):
        published, steps = self.run_pipeline()
        self.assertEqual(steps, ["payload-gate", "draft-asset-gate"])
        self.assertTrue(published)

    def test_tampered_artifact_never_reaches_the_live_channel(self):
        def tamper(fixture):
            fixture.write_file("libmpv-2.dll", b"nope")

        published, steps = self.run_pipeline(mutate=tamper)
        self.assertFalse(published, "a tampered artifact must stop the pipeline")
        self.assertEqual(steps, ["payload-gate"])

    def test_incomplete_draft_never_reaches_the_live_channel(self):
        release = self.fixture.draft_release()
        release["assets"] = [a for a in release["assets"] if a["name"] != "libmpv-2.dll"]
        published, steps = self.run_pipeline(draft_release=release)
        self.assertFalse(published, "an incomplete draft must not be published")
        self.assertEqual(steps, ["payload-gate", "draft-asset-gate"])

    def test_draft_without_a_signature_never_reaches_the_live_channel(self):
        release = self.fixture.without_asset(self.fixture.draft_release(), SIGNATURE_NAME)
        published, steps = self.run_pipeline(draft_release=release)
        self.assertFalse(published, "a release nobody can verify must stay a draft")
        self.assertEqual(steps, ["payload-gate", "draft-asset-gate"])

    def test_signed_but_foreign_manifest_never_reaches_the_live_channel(self):
        def rewrite_urls(fixture):
            for package in fixture.manifest["packages"]:
                package["url"] = package["url"].replace(REPOSITORY, "adult-hub/adult-hub-desktop")
            fixture.write_manifest()

        published, steps = self.run_pipeline(mutate=rewrite_urls)
        self.assertFalse(published, "a manifest for another repository must not be published")
        self.assertEqual(steps, ["payload-gate"])


if __name__ == "__main__":
    raise SystemExit(unittest.main())
