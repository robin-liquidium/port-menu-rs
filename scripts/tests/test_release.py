import hashlib
import json
import plistlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import ci_credentials
import release


class ReleaseTests(unittest.TestCase):
    def test_read_metadata_matches_workspace_and_plist(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.2.3"\n',
                encoding="utf-8",
            )
            (root / "assets").mkdir()
            with open(root / "assets" / "Info.plist", "wb") as fp:
                plistlib.dump(
                    {"CFBundleShortVersionString": "1.2.3", "CFBundleVersion": "7"},
                    fp,
                )
            self.assertEqual(release.read_metadata(root), {"version": "1.2.3", "build": "7"})

    def test_read_metadata_rejects_version_mismatch(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text(
                '[workspace.package]\nversion = "1.2.3"\n',
                encoding="utf-8",
            )
            (root / "assets").mkdir()
            with open(root / "assets" / "Info.plist", "wb") as fp:
                plistlib.dump(
                    {"CFBundleShortVersionString": "1.2.2", "CFBundleVersion": "7"},
                    fp,
                )
            with self.assertRaisesRegex(ValueError, "Version mismatch"):
                release.read_metadata(root)

    def test_read_metadata_rejects_non_integer_build(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text(
                '[workspace.package]\nversion = "1.2.3"\n',
                encoding="utf-8",
            )
            (root / "assets").mkdir()
            with open(root / "assets" / "Info.plist", "wb") as fp:
                plistlib.dump(
                    {"CFBundleShortVersionString": "1.2.3", "CFBundleVersion": "0"},
                    fp,
                )
            with self.assertRaisesRegex(ValueError, "positive integer"):
                release.read_metadata(root)

    def test_changed_archive_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            release, "OUT", Path(directory)
        ), patch.object(release, "github"):
            path = Path(directory) / "app.zip"
            path.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "hash mismatch"):
                release.fetch("v1.0.1", "app.zip", "0" * 64)

    def test_submission_intent_is_saved_before_apple_call(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "app.zip"
            path.write_bytes(b"exact bytes")
            state = {"phase": "build"}
            saved = []

            def save(_tag, value):
                saved.append(json.loads(json.dumps(value)))

            with patch.object(release, "save", side_effect=save), patch.object(
                release, "notary", side_effect=TimeoutError
            ):
                with self.assertRaises(TimeoutError):
                    release.submit("v1.0.1", state, "app", path)

            self.assertEqual(saved[0]["phase"], "app_submitting")
            self.assertEqual(
                saved[0]["app"]["sha256"],
                hashlib.sha256(path.read_bytes()).hexdigest(),
            )
            self.assertNotIn("id", saved[0]["app"])

    def test_pending_apple_result_does_not_advance(self):
        state = {"phase": "app_pending", "app": {"id": "existing-id"}}
        with patch.object(
            release, "notary", return_value={"status": "In Progress"}
        ) as notary, patch.object(release, "save") as save:
            self.assertFalse(release.accepted("v1.0.1", state, "app"))
            save.assert_not_called()
            notary.assert_called_once_with("info", "existing-id")

    def test_rejection_is_persisted(self):
        state = {"phase": "dmg_pending", "dmg": {"id": "existing-id"}}
        with patch.object(
            release, "notary", return_value={"status": "Invalid"}
        ), patch.object(release, "save") as save:
            with self.assertRaises(RuntimeError):
                release.accepted("v1.0.1", state, "dmg")
            self.assertEqual(state["phase"], "dmg_rejected")
            save.assert_called_once()

    def test_ci_credentials_fails_closed_when_secret_missing(self):
        with self.assertRaises(SystemExit) as ctx:
            ci_credentials.load_credentials({"MACOS_CERTIFICATE_P12_BASE64": "abc"})
        self.assertIn("Missing Actions secret", str(ctx.exception))

    def test_draft_with_submission_asset_and_missing_state_fails_closed(self):
        draft = {
            "draft": True,
            "tag_name": "v1.0.1",
            "assets": [{"name": "submission-app.zip", "id": 1}],
        }
        with tempfile.TemporaryDirectory() as directory, patch.object(
            release, "OUT", Path(directory)
        ), patch.object(
            release, "read_metadata", return_value={"version": "1.0.1", "build": "2"}
        ), patch.object(
            release,
            "call",
            side_effect=[
                "deadbeef",  # git rev-parse HEAD
                "deadbeef",  # git rev-list -n 1 tag
                "",  # git status --porcelain
                "",  # git fetch origin main
                "",  # git merge-base --is-ancestor
            ],
        ), patch.object(release, "lookup", return_value=draft):
            with self.assertRaisesRegex(RuntimeError, "without release-state.json"):
                release.advance("v1.0.1")


if __name__ == "__main__":
    unittest.main()
