# Releasing

This file tells how Bot Swarm gets a version number and how to make a release.

## Version numbers

Bot Swarm uses [Semantic Versioning](https://semver.org/). A tag is `v` and the version: `v0.2.0`, `v1.0.0`, `v1.0.0-rc.1`.

The plan names three milestones. Each milestone is a minor version of `1.x`. The milestone name goes in the release title, not in the tag:

| Milestone (plan name) | Version | Tag | Contents |
| :-------------------- | :------ | :-- | :------- |
| before `v1.0-mac` | `0.x.y` | `v0.2.0`, `v0.3.0`, ... | Preview builds. Anything can change. |
| `v1.0-mac` | `1.0.0` | `v1.0.0` | macOS desktop and core (plan phases 1 to 7). |
| `v1.1-fed` (`v1.1-federated`) | `1.1.0` | `v1.1.0` | Linux headless daemon and federation (phase 8). |
| `v1.2-mob` (`v1.2-mobile`) | `1.2.0` | `v1.2.0` | Mobile remote client (phase 9). |

Rules:

- A patch release (`1.0.1`) only fixes bugs. It does not change the database schema, the IPC contract, the federation protocol or file formats in a way that breaks old data.
- Before `1.0.0`, a minor release (`0.3.0`) can break things. Say so in `CHANGELOG.md`.
- A release candidate is `X.Y.Z-rc.N`. Use it before each milestone.
- Do not use the milestone names (`v1.0-mac`) as tags. They are not valid semver, and tools that read versions fail on them.

### Where the version is

All of these must hold the same version. Today they all say `0.1.0`.

- `Cargo.toml`: `[workspace.package] version`. All crates and apps inherit it.
- `apps/bs-desktop/tauri.conf.json` and `apps/bs-mobile/tauri.conf.json`: `"version"`.
- `package.json`, `packages/skin-sdk/package.json` and `apps/bs-mobile/package.json`: `"version"`.
- `package-lock.json`: run `npm install --package-lock-only` after you change the `package.json` files.
- `Cargo.lock`: run `cargo update --workspace` (or any `cargo build`) after you change `Cargo.toml`.

`apps/bs-desktop/scripts/package-macos.sh` reads the version from `Cargo.toml` and writes it into `Info.plist`.

## Make a release

1. Make sure `main` is green in CI.
2. Pick the version. Use the table above.
3. Change the version in every file in [Where the version is](#where-the-version-is).
4. In `CHANGELOG.md`, rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD`. Add a new, empty `## [Unreleased]` above it.
5. Commit: `chore(release): X.Y.Z`.
6. Make an annotated tag on that commit:

   ```sh
   git tag -a vX.Y.Z -m "Bot Swarm X.Y.Z"
   ```

7. Push the commit, then the tag:

   ```sh
   git push origin main
   git push origin vX.Y.Z
   ```

8. Check the release on GitHub. Copy the section of `CHANGELOG.md` into the release notes. For a milestone, put its name in the title, for example "Bot Swarm 1.0.0 (v1.0-mac)".

Never move or delete a tag after you push it. If a release is bad, make a new patch release.

## Signing and notarization (macOS)

`apps/bs-desktop/scripts/package-macos.sh` signs the app ad hoc (`codesign --sign -`). An ad-hoc app runs on the machine that built it. On another Mac, Gatekeeper blocks it. To give the app to other people, you must sign it with a Developer ID and notarize it.

You need:

1. A paid Apple Developer Program membership.
2. A **Developer ID Application** certificate. Export it with its private key as a `.p12` file, with a password.
3. An app-specific password for your Apple ID (appleid.apple.com → Sign-In and Security → App-Specific Passwords), or an App Store Connect API key.
4. Your Team ID (10 characters, on developer.apple.com → Membership).

The signature must use the hardened runtime (`codesign --options runtime`) and the entitlements in `apps/bs-desktop/entitlements.plist`. Notarization refuses an app without the hardened runtime.

Steps by hand:

```sh
codesign --force --deep --options runtime --timestamp \
  --entitlements apps/bs-desktop/entitlements.plist \
  --sign "Developer ID Application: <Name> (<TEAMID>)" "Bot Swarm.app"
ditto -c -k --keepParent "Bot Swarm.app" BotSwarm.zip
xcrun notarytool submit BotSwarm.zip --apple-id <id> --password <app-specific password> \
  --team-id <TEAMID> --wait
xcrun stapler staple "Bot Swarm.app"
spctl --assess --type execute --verbose "Bot Swarm.app"
```

Notes:

- `tauri.conf.json` sets `macOSPrivateApi: true`. This is allowed for Developer ID apps, but not in the Mac App Store.
- Keep the certificate and passwords out of the repository. Store them as GitHub Actions secrets only.

## Updates

The app does not update itself from the internet yet. The tray item **Restart to Update** only follows local builds from `./run.sh` (see the README).

A remote updater needs:

- `tauri-plugin-updater` in `apps/bs-desktop`, with an Ed25519 update key pair. The public key goes in `tauri.conf.json`. The private key is a CI secret.
- An update feed (a static JSON file, for example on GitHub Releases) that lists the version, the signed archive URL and its signature.
- A signed and notarized app. The updater replaces the app bundle, so Gatekeeper checks the new bundle.

This is plan task `T7.5` follow-up work. It is not wired.
