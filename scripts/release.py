#!/usr/bin/env python3
"""Build, notarize, and resume tagged Port Menu releases on GitHub."""

import argparse
import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path
from typing import Optional

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"
APP = DIST / "Port Menu.app"
OUT = DIST / "release"
APP_NAME = "Port Menu"
REPO = "robin-liquidium/port-menu-rs"
BASE = f"https://github.com/{REPO}/releases"


def call(*args: object, env: Optional[dict[str, str]] = None, input_text: Optional[str] = None) -> str:
    return subprocess.run(
        list(map(str, args)),
        cwd=ROOT,
        env=env,
        check=True,
        text=True,
        input=input_text,
        stdout=subprocess.PIPE,
    ).stdout.strip()


def github(*args: object) -> str:
    return call("gh", *args)


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_metadata(root: Path = ROOT) -> dict[str, str]:
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    cargo_version = cargo["workspace"]["package"]["version"]

    plist = plistlib.loads((root / "assets" / "Info.plist").read_bytes())
    plist_version = str(plist.get("CFBundleShortVersionString", ""))
    build = str(plist.get("CFBundleVersion", ""))

    if not re.fullmatch(r"\d+\.\d+\.\d+", cargo_version):
        raise ValueError(f"Cargo.toml version must be MAJOR.MINOR.PATCH: {cargo_version!r}")
    if plist_version != cargo_version:
        raise ValueError(
            f"Version mismatch: Cargo.toml has {cargo_version}, assets/Info.plist has {plist_version}"
        )
    if not build.isdigit() or int(build) < 1:
        raise ValueError(f"CFBundleVersion must be a positive integer: {build!r}")

    return {"version": cargo_version, "build": build}


def upload(tag: str, path: Path) -> None:
    github("release", "upload", tag, path, "--clobber", "-R", REPO)


def fetch(tag: str, name: str, checksum: Optional[str] = None) -> Path:
    OUT.mkdir(parents=True, exist_ok=True)
    github("release", "download", tag, "--pattern", name, "--dir", OUT, "--clobber", "-R", REPO)
    path = OUT / name
    if checksum and sha(path) != checksum:
        raise ValueError(f"Artifact hash mismatch: {name}")
    return path


def lookup(tag: str) -> Optional[dict]:
    pages = json.loads(
        github("api", "--paginate", "--slurp", f"repos/{REPO}/releases?per_page=100")
    )
    releases = [release for page in pages for release in page]
    if any(release["draft"] and release["tag_name"] != tag for release in releases):
        raise ValueError("Another draft is pending; finish it before starting a new release")
    return next((release for release in releases if release["tag_name"] == tag), None)


def save(tag: str, state: dict) -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    path = OUT / "release-state.json"
    path.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")
    upload(tag, path)


def notary(*args: object) -> dict:
    if os.environ.get("NOTARY_PROFILE"):
        auth = ["--keychain-profile", os.environ["NOTARY_PROFILE"]]
    else:
        auth = [
            "--key",
            os.environ["NOTARY_KEY_PATH"],
            "--key-id",
            os.environ["APP_STORE_CONNECT_KEY_ID"],
            "--issuer",
            os.environ["APP_STORE_CONNECT_ISSUER_ID"],
        ]
    return json.loads(call("xcrun", "notarytool", *args, *auth, "--output-format", "json"))


def submit(tag: str, state: dict, kind: str, path: Path) -> None:
    state.update(phase=f"{kind}_submitting")
    state[kind] = {"file": path.name, "sha256": sha(path)}
    save(tag, state)
    result = notary("submit", path)
    state[kind]["id"] = result["id"]
    state["phase"] = f"{kind}_pending"
    save(tag, state)


def accepted(tag: str, state: dict, kind: str) -> bool:
    result = notary("info", state[kind]["id"])
    status = result["status"]
    print(f"{kind}: {status}", flush=True)
    if status == "In Progress":
        return False
    if status != "Accepted":
        state["phase"] = f"{kind}_rejected"
        save(tag, state)
        raise RuntimeError(f"Apple {status}: inspect notarytool log {state[kind]['id']}")
    return True


def archive_app(app_path: Path, zip_path: Path) -> None:
    zip_path.parent.mkdir(parents=True, exist_ok=True)
    zip_path.unlink(missing_ok=True)
    call("ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", app_path, zip_path)


def build_dmg(app_path: Path, dmg_path: Path, signing_identity: Optional[str] = None) -> Path:
    if not app_path.is_dir():
        raise FileNotFoundError(f"Missing app bundle: {app_path}")

    dmg_path.parent.mkdir(parents=True, exist_ok=True)
    dmg_path.unlink(missing_ok=True)

    with tempfile.TemporaryDirectory(prefix="port-menu-dmg-") as tmp:
        staging = Path(tmp) / "dmg-root"
        staging.mkdir()
        call("/usr/bin/ditto", app_path, staging / f"{APP_NAME}.app")
        (staging / "Applications").symlink_to("/Applications")
        call(
            "/usr/bin/hdiutil",
            "create",
            "-volname",
            APP_NAME,
            "-srcfolder",
            staging,
            "-ov",
            "-format",
            "UDZO",
            "-fs",
            "APFS",
            dmg_path,
        )

    if signing_identity and signing_identity != "-":
        call("/usr/bin/codesign", "--force", "--timestamp", "--sign", signing_identity, dmg_path)

    return dmg_path


def verify_dmg(dmg_path: Path) -> None:
    if not dmg_path.is_file():
        raise FileNotFoundError(f"Missing DMG: {dmg_path}")
    call("/usr/bin/hdiutil", "verify", dmg_path)

    with tempfile.TemporaryDirectory(prefix="port-menu-dmg-verify-") as mount_dir:
        mount = Path(mount_dir)
        attach_plist = call(
            "/usr/bin/hdiutil",
            "attach",
            "-readonly",
            "-nobrowse",
            "-plist",
            "-mountpoint",
            mount,
            dmg_path,
        )
        try:
            entities = plistlib.loads(attach_plist.encode("utf-8")).get("system-entities", [])
            if not any(entity.get("content-hint") == "Apple_APFS" for entity in entities):
                raise ValueError("DMG does not use an APFS filesystem")

            bundled_app = mount / f"{APP_NAME}.app"
            if not bundled_app.is_dir():
                raise ValueError(f"DMG is missing {APP_NAME}.app")
            call("codesign", "--verify", "--deep", "--strict", bundled_app)

            applications = mount / "Applications"
            if not applications.is_symlink() or os.readlink(applications) != "/Applications":
                raise ValueError("DMG is missing the /Applications drop link")
        finally:
            detach = subprocess.run(
                ["/usr/bin/hdiutil", "detach", str(mount)],
                cwd=ROOT,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            if detach.returncode != 0:
                subprocess.run(
                    ["/usr/bin/hdiutil", "detach", "-force", str(mount)],
                    cwd=ROOT,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )


def validate(path: Path, kind: str) -> None:
    call("xcrun", "stapler", "staple", path)
    call("xcrun", "stapler", "validate", path)
    if kind == "app":
        call("codesign", "--verify", "--deep", "--strict", path)
        call("spctl", "--assess", "--type", "execute", "--verbose=2", path)
    else:
        verify_dmg(path)
        call(
            "spctl",
            "--assess",
            "--type",
            "open",
            "--context",
            "context:primary-signature",
            "--verbose=2",
            path,
        )


def build_notes(tag: str) -> str:
    prev = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", f"{tag}^"],
        cwd=ROOT,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    if prev.returncode == 0 and prev.stdout.strip():
        prev_tag = prev.stdout.strip()
        log = call("git", "log", f"{prev_tag}..{tag}", "--pretty=format:- %s")
    else:
        log = call("git", "log", "-n", "10", tag, "--pretty=format:- %s")

    lines = [line for line in log.splitlines() if line and not line.startswith("- chore: release ")]
    body = "\n".join(lines) if lines else "- Maintenance release."
    return f"{body}\n\nSigned and notarized for macOS 14+ on Apple Silicon (arm64).\n"


def publish_artifacts(tag: str, state: dict, version: str) -> None:
    submitted_dmg = fetch(tag, state["dmg"]["file"], state["dmg"]["sha256"])
    validate(submitted_dmg, "dmg")
    versioned_dmg = OUT / f"Port-Menu-{version}-arm64.dmg"
    stable_dmg = OUT / "Port-Menu-arm64.dmg"
    shutil.copy2(submitted_dmg, versioned_dmg)
    shutil.copy2(versioned_dmg, stable_dmg)

    versioned_zip = fetch(tag, state["app_zip"]["file"], state["app_zip"]["sha256"])
    stable_zip = OUT / "Port-Menu-arm64.zip"
    shutil.copy2(versioned_zip, stable_zip)

    evidence = OUT / "notarization.json"
    evidence.write_text(
        json.dumps(
            {
                "commit": state["commit"],
                "version": version,
                "app": state["app"],
                "dmg": state["dmg"],
                "status": "Accepted",
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )

    files = [versioned_dmg, stable_dmg, versioned_zip, stable_zip, evidence]
    checksums = OUT / "SHA256SUMS"
    checksums.write_text("".join(f"{sha(path)}  {path.name}\n" for path in files), encoding="utf-8")
    files.append(checksums)

    for path in files:
        upload(tag, path)
    state["final"] = {path.name: sha(path) for path in files}
    state["phase"] = "ready"
    save(tag, state)


def advance(tag: str) -> None:
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise ValueError("Use vMAJOR.MINOR.PATCH")

    OUT.mkdir(parents=True, exist_ok=True)
    metadata = read_metadata()
    version = metadata["version"]
    commit = call("git", "rev-parse", "HEAD")
    if tag != f"v{version}" or call("git", "rev-list", "-n", "1", tag) != commit:
        raise ValueError("Checkout, tag, and Cargo.toml/Info.plist version must agree")
    if call("git", "status", "--porcelain"):
        raise ValueError("Release requires a clean checkout")

    call("git", "fetch", "origin", "main")
    call("git", "merge-base", "--is-ancestor", commit, "origin/main")

    current = lookup(tag)
    if current and not current["draft"]:
        print("Already published: " + current["html_url"])
        return

    if not current:
        notes = OUT / "notes.md"
        notes.write_text(build_notes(tag), encoding="utf-8")
        github(
            "release",
            "create",
            tag,
            "--verify-tag",
            "--draft",
            "--title",
            f"Port Menu v{version}",
            "--notes-file",
            notes,
            "-R",
            REPO,
        )
        current = lookup(tag)
        if not current:
            print("Draft created; rerun after GitHub finishes indexing it.")
            return

    asset_names = {asset["name"] for asset in current["assets"]}
    if "release-state.json" in asset_names:
        state = json.loads(fetch(tag, "release-state.json").read_text(encoding="utf-8"))
        if state["commit"] != commit or state["version"] != version:
            raise ValueError("Draft belongs to another commit or version")
    elif asset_names.intersection({"submission-app.zip", "submission-dmg.dmg"}):
        raise RuntimeError(
            "Draft already has submission assets without release-state.json; reconcile Apple state before continuing"
        )
    else:
        state = {"commit": commit, "version": version, "build": metadata["build"], "phase": "build"}
        save(tag, state)

    if state["phase"].endswith(("_submitting", "_rejected")):
        raise RuntimeError("Reconcile Apple state before continuing: " + state["phase"])

    signing_identity = os.environ.get("CODE_SIGN_IDENTITY") or os.environ.get("SIGNING_IDENTITY", "")

    if state["phase"] == "build":
        if not signing_identity or signing_identity == "-":
            raise ValueError("Developer ID signing is required")
        build_env = os.environ.copy()
        build_env["CODE_SIGN_IDENTITY"] = signing_identity
        call(ROOT / "scripts" / "build-app.sh", env=build_env)
        submission = OUT / "submission-app.zip"
        archive_app(APP, submission)
        upload(tag, submission)
        submit(tag, state, "app", submission)

    if state["phase"] == "app_pending":
        if not accepted(tag, state, "app"):
            return
        source = fetch(tag, state["app"]["file"], state["app"]["sha256"])
        extracted_root = OUT / "stapled-app"
        shutil.rmtree(extracted_root, ignore_errors=True)
        extracted_root.mkdir(parents=True, exist_ok=True)
        call("ditto", "-x", "-k", source, extracted_root)
        stapled_app = extracted_root / f"{APP_NAME}.app"
        validate(stapled_app, "app")

        app_zip = OUT / f"Port-Menu-{version}-arm64.zip"
        archive_app(stapled_app, app_zip)
        upload(tag, app_zip)
        state["app_zip"] = {"file": app_zip.name, "sha256": sha(app_zip)}

        if not signing_identity or signing_identity == "-":
            raise ValueError("Developer ID signing is required for DMG")
        dmg = OUT / "submission-dmg.dmg"
        build_dmg(stapled_app, dmg, signing_identity=signing_identity)
        verify_dmg(dmg)
        upload(tag, dmg)
        submit(tag, state, "dmg", dmg)

    if state["phase"] == "dmg_pending":
        if not accepted(tag, state, "dmg"):
            return
        publish_artifacts(tag, state, version)

    if state["phase"] == "ready":
        for filename, checksum in state["final"].items():
            fetch(tag, filename, checksum)
        current = lookup(tag)
        if current:
            for asset in current["assets"]:
                if asset["name"] in ("submission-app.zip", "submission-dmg.dmg"):
                    github("api", f"repos/{REPO}/releases/assets/{asset['id']}", "-X", "DELETE")
        github("release", "edit", tag, "--draft=false", "--latest", "-R", REPO)
        print("Published " + BASE + "/tag/" + tag)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag", nargs="?", help="Release tag vMAJOR.MINOR.PATCH")
    parser.add_argument(
        "--check-metadata",
        action="store_true",
        help="Validate Cargo.toml and assets/Info.plist version metadata",
    )
    parser.add_argument(
        "--verify-dmg",
        action="store_true",
        help="Build and verify an unsigned/ad-hoc APFS DMG from dist/Port Menu.app",
    )
    args = parser.parse_args()

    if args.check_metadata:
        meta = read_metadata()
        print(f"Metadata OK: v{meta['version']} (build {meta['build']})")
        return

    if args.verify_dmg:
        dmg = OUT / f"{APP_NAME}-ci-check.dmg"
        signing_identity = os.environ.get("CODE_SIGN_IDENTITY") or os.environ.get("SIGNING_IDENTITY", "-")
        build_dmg(APP, dmg, signing_identity=signing_identity)
        verify_dmg(dmg)
        dmg.unlink(missing_ok=True)
        print("DMG build and layout verification OK")
        return

    if not args.tag:
        parser.error("tag is required unless --check-metadata or --verify-dmg is set")
    advance(args.tag)


if __name__ == "__main__":
    main()
