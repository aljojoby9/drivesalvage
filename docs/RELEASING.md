# Releasing DriveSalvage

## One-time setup

1. **Give DriveSalvage its own repository.** The GitHub workflows in `.github/workflows`
   only run when this folder is the root of a repository.
2. **Code-signing certificates** (optional but strongly recommended; without them users
   see security warnings, as described in the README):

   | Platform | What to buy | Approx. cost |
   |---|---|---|
   | Windows | An OV or EV code-signing certificate (DigiCert, Sectigo, SSL.com...), exported as a `.pfx` | $200-500 / year |
   | macOS | Apple Developer Program membership, then a *Developer ID Application* certificate exported as a `.p12` | $99 / year |

   EV certificates usually live on a hardware token or a cloud HSM and cannot be exported
   to a `.pfx`. If you buy one, replace the `signtool` call in
   `scripts/build-windows.ps1` with the vendor's signing tool.

3. **Repository secrets** (*Settings → Secrets and variables → Actions*). Any that are
   missing simply produce an unsigned build:

   | Secret | Value |
   |---|---|
   | `WINDOWS_CERT_PFX_BASE64` | `base64` of the `.pfx` file |
   | `WINDOWS_CERT_PASSWORD` | Its password |
   | `APPLE_CERT_P12_BASE64` | `base64` of the Developer ID `.p12` |
   | `APPLE_CERT_PASSWORD` | Its password |
   | `APPLE_SIGNING_IDENTITY` | e.g. `Developer ID Application: Example Corp (ABCDE12345)` |
   | `APPLE_ID` | Apple ID email used for notarization |
   | `APPLE_TEAM_ID` | 10-character team ID |
   | `APPLE_APP_PASSWORD` | An app-specific password for that Apple ID |

   Optional repository *variable* `BUNDLE_ID` (default `com.drivesalvage.app`). Set it
   to your company's reverse-DNS name, and never change it after the first release.

## Each release

1. Update `version` in the root `Cargo.toml` (e.g. `1.2.0`) and merge to `main` with CI
   green.
2. Tag and push: `git tag v1.2.0 && git push origin v1.2.0`. The build scripts refuse a
   tag that does not match `Cargo.toml`.
3. The **Release** workflow builds, signs and notarizes:
   - `DriveSalvage-Setup-1.2.0-x64.exe`
   - `DriveSalvage-1.2.0-macOS-universal.dmg` (Intel and Apple silicon)
   - `SHA256SUMS.txt`

   It publishes them as a GitHub release. Link employees to the release page, or copy the
   files to your intranet download page.

## Building locally

- **Windows installer:** install Inno Setup 6 (`winget install JRSoftware.InnoSetup`),
  then run `.\scripts\build-windows.ps1`. Output: `dist\`.
- **macOS disk image:** on a Mac with Xcode command line tools, run
  `bash scripts/build-macos.sh`. A `.dmg` can only be built on macOS.

## Before announcing a release

- CI is green: lint and tests on Windows and macOS, plus the recovery acceptance tests on
  generated disk images.
- On a spare USB stick, on both platforms: image it, scan, recover a few files, and
  open them.
- Install over the previous version to confirm upgrades work. The installer's `AppId` in
  `packaging/windows/DriveSalvage.iss` must never change.
