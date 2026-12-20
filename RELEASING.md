# Releasing Port Menu

Public releases are built on Apple Silicon (`arm64`, macOS 14+), signed inside-out with Developer ID, notarized by Apple, stapled, and distributed on GitHub Releases as both a DMG and a ZIP alongside `notarization.json` and `SHA256SUMS`.

## Credentials

GitHub Actions requires five repository secrets:

- `MACOS_CERTIFICATE_P12_BASE64`
- `MACOS_CERTIFICATE_PASSWORD`
- `APP_STORE_CONNECT_KEY_P8_BASE64`
- `APP_STORE_CONNECT_KEY_ID`
- `APP_STORE_CONNECT_ISSUER_ID`

The release workflow loads them into an ephemeral keychain inside `$RUNNER_TEMP` and deletes the temporary keychain and key files in an `if: always()` cleanup step. Never commit credentials.

## Release procedure

1. Update `[workspace.package].version` in `Cargo.toml`, update `Cargo.lock` (e.g. `cargo test --workspace`), and bump `CFBundleShortVersionString` (matching `Cargo.toml`) and integer `CFBundleVersion` (strictly increasing) in `assets/Info.plist`.
2. Verify locally:
   ```bash
   cargo test --workspace
   python3 -m unittest discover -s scripts/tests -p 'test_*.py'
   python3 scripts/release.py --check-metadata
   ./scripts/build-app.sh
   python3 scripts/release.py --verify-dmg
   ```
3. Merge to `main` and wait for the `CI` workflow (`checks` and `package` jobs) to pass on that commit.
4. Fetch `origin/main` and create + push an immutable annotated tag on `origin/main` matching `vMAJOR.MINOR.PATCH`:
   ```bash
   git fetch origin main
   git tag -a vX.Y.Z origin/main -m "Port Menu vX.Y.Z"
   git push origin vX.Y.Z
   ```
5. The `Release` workflow creates a draft release, submits the signed app archive and then the signed APFS DMG to Apple notarization, and persists submission IDs + SHA-256 digests in `release-state.json`. Scheduled runs resume any pending draft automatically without rebuilding or resubmitting pending artifacts.
6. Once Apple accepts both submissions, the workflow staples and validates the app and DMG (`codesign`, `stapler`, `hdiutil verify`, `spctl`), uploads `Port-Menu-X.Y.Z-arm64.dmg`, `Port-Menu-arm64.dmg`, `Port-Menu-X.Y.Z-arm64.zip`, `Port-Menu-arm64.zip`, `notarization.json`, and `SHA256SUMS`, removes temporary submission archives, and publishes the release.

## Recovery

Only one draft release may be active at a time. Local `xcrun notarytool` commands require authentication via `--key <AuthKey.p8> --key-id <KEY_ID> --issuer <ISSUER_ID>` (or `--keychain-profile <PROFILE>`).

- **Pending notarization (`app_pending` / `dmg_pending`):** Wait for the scheduled `Release` run (every 20 minutes) or trigger `workflow_dispatch` with `tag: vX.Y.Z`.
- **Interrupted submission (`*_submitting`) or missing `release-state.json`:** Check `xcrun notarytool history --key <p8> --key-id <id> --issuer <issuer>` to see whether Apple received the submission. Either reconstruct and upload `release-state.json` with `commit`, `version`, `phase` (`app_pending` or `dmg_pending`), and the verified `{file, sha256, id}` metadata from the draft's assets (including `app_zip: {file, sha256}` when resuming `dmg_pending`), or delete the incomplete draft release and re-run `workflow_dispatch` for the tag if no submission reached Apple.
- **Rejected notarization (`*_rejected`):** Inspect `xcrun notarytool log <id> --key <p8> --key-id <id> --issuer <issuer>`, delete the rejected draft release, fix the issue on `main`, and cut a new patch version tag (never move a pushed tag).
- **Tag pushed while another draft was pending:** Once the earlier draft publishes, trigger `workflow_dispatch` on the `Release` workflow with the waiting `tag` (`vX.Y.Z`).

