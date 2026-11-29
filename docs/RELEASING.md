# Releasing

Releases are automatic.

1. Merge a pull request into `main`.
2. When CI passes, [Auto release](../.github/workflows/auto-release.yml) publishes a new version:
   - **minor** (0.4.0 → 0.5.0) if `CHANGELOG.md` has `### Added`, `### Changed` or `### Removed` under **Unreleased**;
   - **patch** (0.4.0 → 0.4.1) otherwise.
3. It sets the version in `Cargo.toml`, moves the Unreleased entries under the new version, and commits that as `Release vX.Y.Z [skip ci]`. Then it tags the commit, builds the binary on Ubuntu 24.04 and publishes the GitHub release with its SHA-256.

Changes that only touch documentation (`*.md`, `docs/`, `.github/`) don't trigger a release.

To release by hand, set the version in `Cargo.toml` and push a `vX.Y.Z` tag. [release.yml](../.github/workflows/release.yml) builds and publishes it.

## How servers update

- The app checks GitHub for the latest release once an hour and shows it in **Settings**.
- **Update** runs the root service `browser-t-update`. It downloads the release, checks the SHA-256, installs it and restarts the app.
