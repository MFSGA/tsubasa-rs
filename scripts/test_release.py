"""Exercise the release gates without network access or write credentials."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import release


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.tag = "v" + release.VERSION
        self.sha = "1" * 40
        self.dist = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {
            "GITHUB_REF": "refs/heads/master", "GITHUB_REPOSITORY": "sample/relay",
            "GITHUB_RUN_ID": "1", "GITHUB_STEP_SUMMARY": str(self.dist / "summary"),
        }))
        self.enterContext(patch.object(release, "DIST", self.dist))
        self.output = self.enterContext(patch.object(release, "output", return_value=self.sha))
        self.api = self.enterContext(patch.object(release, "api"))
        self.head = {"commit": {"sha": self.sha}}

    def test_stable_versions_only(self):
        for bad in ["1.2.3", "v1", "v01.2.3", "v1.2.3-beta", "v1.2.3\n", "v1.2.3;echo"]:
            with self.assertRaises(ValueError):
                release.version(bad)
        self.assertGreater(release.version("v0.10.0"), release.version("v0.9.9"))

    def test_wrong_version_or_branch(self):
        with self.assertRaisesRegex(ValueError, "match Cargo"):
            release.check("v99.99.99", self.sha)
        os.environ["GITHUB_REF"] = "refs/heads/other"
        with self.assertRaisesRegex(ValueError, "dispatch on master"):
            release.check(self.tag, self.sha)
        self.api.assert_not_called()

    def test_existing_or_older_release(self):
        for tag in [self.tag, "v99.99.99"]:
            self.api.return_value = [[{"tag_name": tag, "draft": False, "prerelease": False}]]
            with self.assertRaises(ValueError):
                release.check(self.tag, self.sha)

    def test_signed_tag_and_moved_head(self):
        tag = {"ref": "refs/tags/" + self.tag, "object": {"type": "tag", "sha": "a" * 40}}
        peeled = {"object": {"type": "commit", "sha": self.sha}}
        self.api.side_effect = [[tag], peeled, self.head]
        release.check_target(self.tag, self.sha)
        self.api.side_effect = [[tag], peeled]
        with self.assertRaisesRegex(ValueError, "elsewhere"):
            release.check_target(self.tag, "2" * 40)
        self.api.side_effect = [[], self.head]
        with self.assertRaisesRegex(ValueError, "master moved"):
            release.check_target(self.tag, "2" * 40)

    def test_bad_upload_stays_private(self):
        for name in [*release.TARGETS.values(), "SHA256SUMS"]:
            (self.dist / name).write_text(name)
        assets = [{"name": p.name, "state": "uploaded", "digest": "sha256:" + release.digest(p)}
                  for p in self.dist.iterdir()]
        draft = {"tag_name": self.tag, "draft": True, "target_commitish": self.sha,
                 "id": 2, "assets": assets}
        correct = assets[0]["digest"]
        assets[0]["digest"] = "sha256:bad"
        self.api.side_effect = [[], [], self.head, [[draft]]]
        with self.assertRaisesRegex(ValueError, "digest"):
            release.publish(self.tag, self.sha)
        self.assertFalse(any("PATCH" in c.args for c in self.api.call_args_list))
        assets[0]["digest"] = correct
        self.api.side_effect = [[], [], self.head, [[draft]], [], self.head,
                                {"draft": False, "prerelease": False, "html_url": "local"},
                                {"sha": self.sha}]
        release.publish(self.tag, self.sha)
        self.assertIn("make_latest=true", self.api.call_args_list[-2].args)


if __name__ == "__main__":
    unittest.main()
