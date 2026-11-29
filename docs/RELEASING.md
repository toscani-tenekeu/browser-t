# Releasing

Releases are built by GitHub Actions from a version tag.

1. Set the new version in `Cargo.toml`.
2. In `CHANGELOG.md`, move the **Unreleased** entries under a new heading: `## [X.Y.Z] - YYYY-MM-DD`.
3. Merge these changes to `main`.
4. Tag and push:

   ```sh
   git tag vX.Y.Z && git push origin vX.Y.Z
   ```

The [release workflow](../.github/workflows/release.yml) then builds the binary on Ubuntu 24.04 and publishes a GitHub release with these files:

- `browser-t-X.Y.Z-linux-x86_64.tar.gz` (binary, deploy files, installer)
- `browser-t-X.Y.Z-linux-x86_64.tar.gz.sha256`

The release notes are taken from that version's section of `CHANGELOG.md`.

## How servers update

- The app checks the latest release on GitHub once an hour and shows it in **Settings**.
- **Update** asks the root service `browser-t-update` to do the work. It downloads the release, checks the SHA-256, installs the binary and the deploy files, and restarts the app.
- The result is written to `/var/lib/browser-t/update.json`, which the app shows.

Use semantic versions: patch for fixes, minor for features, major for breaking changes.
