"""Exercise release choices and the master write boundary without GitHub."""
import base64
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import release
import release_version as rv


class VersionTests(unittest.TestCase):
    def setUp(self):
        self.base, self.new = "1" * 40, "2" * 40
        self.tag = rv.resolve(release.VERSION, "patch")
        self.dir = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {
            "GITHUB_REPOSITORY": "example/relay", "GITHUB_REF": "refs/heads/master",
            "GITHUB_SHA": self.base, "GITHUB_STEP_SUMMARY": str(self.dir / "summary"),
            "GITHUB_OUTPUT": str(self.dir / "output"),
        }))
        self.enterContext(patch.object(release, "output", return_value=self.base))
        self.api = self.enterContext(patch.object(release, "api"))
        self.head = {"commit": {"sha": self.base}}

    def test_choices(self):
        for bump, expected in [("patch", "v0.9.10"), ("minor", "v0.10.0"), ("major", "v1.0.0")]:
            self.assertEqual(rv.resolve("0.9.9", bump), expected)
        for exact in ["1.2.3", "v1.2.3"]:
            self.assertEqual(rv.resolve("0.9.9", "exact", exact), "v1.2.3")
        self.assertEqual(rv.resolve("1.2.3", "exact", "v1.2.3"), "v1.2.3")

    def test_invalid_choices(self):
        cases = [("exact", t) for t in ["", "v1.2.2", "v2", "v02.0.0", "2.0.0-rc.1",
                                        "2.0.0+meta", "2.0.0\ntag=foo", "2.0.0; echo"]]
        for bump, tag in cases + [("patch", "v9.0.0"), ("other", "")]:
            with self.subTest(bump=bump, tag=tag), self.assertRaises(ValueError):
                rv.resolve("1.2.3", bump, tag)
        with self.assertRaises(ValueError):
            rv.resolve(f"1.2.{2**64-1}", "patch")

    def test_only_root_versions_are_updated(self):
        updated = rv.version_files(self.tag)
        self.assertEqual(set(updated), {"Cargo.toml", "Cargo.lock"})
        for name, content in updated.items():
            old = (release.ROOT / name).read_bytes()
            self.assertEqual(len(content.splitlines()), len(old.splitlines()))
            edits = [(a, b) for a, b in zip(old.splitlines(), content.splitlines()) if a != b]
            self.assertEqual(edits, [(f'version = "{release.VERSION}"'.encode(),
                                      f'version = "{self.tag[1:]}"'.encode())])
            self.assertIn("package", tomllib.loads(content.decode()))
        self.assertEqual(rv.version_files("v" + release.VERSION), {})

    def test_preview_has_no_writes(self):
        self.api.side_effect = [[], [], self.head]
        with patch.object(rv, "commit_version") as create:
            rv.run("plan", "patch", "")
            create.assert_not_called()
        self.assertEqual((self.dir / "output").read_text(), f"tag={self.tag}\n")
        self.assertIn(self.tag, (self.dir / "summary").read_text())

    def test_reject_stale_master_tag_collision_or_draft_before_writing(self):
        ref = {"ref": "refs/tags/" + self.tag, "object": {"type": "commit", "sha": self.base}}
        draft = {"tag_name": self.tag, "draft": True, "prerelease": False}
        for responses in [[[], [], {"commit": {"sha": self.new}}], [[], [ref]], [[[draft]]]]:
            self.api.side_effect = responses
            with patch.object(rv, "commit_version") as create:
                with self.assertRaises(ValueError):
                    rv.run("prepare", "exact", self.tag)
                create.assert_not_called()

    def test_only_reuse_ci_for_the_same_commit(self):
        current = "v" + release.VERSION
        for head, tested in [(self.new, "false"), (self.base, "true")]:
            run = {"head_sha": head, "conclusion": "success", "html_url": "local"}
            self.api.side_effect = [[], [], self.head, {"workflow_runs": [run]}]
            with patch.object(rv, "commit_version") as create:
                rv.run("prepare", "exact", current)
                create.assert_not_called()
            self.assertTrue((self.dir / "output").read_text().endswith(
                f"sha={self.base}\ntested={tested}\n"))

    def test_commit_is_conditional_and_build_uses_new_sha(self):
        files = rv.version_files(self.tag)
        real = subprocess.check_output
        changed = [{"status": "modified", "filename": path,
                    "sha": real(["git", "hash-object", "--stdin"], input=data).decode().strip()}
                   for path, data in files.items()]
        commit = {"commit": {"verification": {"verified": True}},
                  "parents": [{"sha": self.base}], "files": changed}

        def github(command, **kwargs):
            if command[0] == "git":
                return real(command, **kwargs)
            self.assertEqual(command, ["gh", "api", "graphql", "--input", "-"])
            request = json.loads(kwargs["input"])["variables"]["input"]
            self.assertEqual(request["expectedHeadOid"], self.base)
            self.assertEqual(request["branch"]["branchName"], "master")
            self.assertEqual({f["path"]: base64.b64decode(f["contents"])
                              for f in request["fileChanges"]["additions"]}, files)
            return json.dumps({"data": {"createCommitOnBranch": {"commit": {"oid": self.new}}}})

        with patch.object(subprocess, "check_output", side_effect=github):
            self.api.side_effect = [[], [], self.head, commit, [], {"commit": {"sha": self.new}}]
            rv.run("prepare", "exact", self.tag)
            self.assertIn(f"sha={self.new}\ntested=false\n", (self.dir / "output").read_text())
            for override in [{"files": changed[:1]}, {"parents": []},
                             {"commit": {"verification": {"verified": False}}}]:
                self.api.side_effect = [{**commit, **override}]
                with self.assertRaises(ValueError):
                    rv.commit_version(self.base, self.tag, files)


if __name__ == "__main__":
    unittest.main()
