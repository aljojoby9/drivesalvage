---
name: verify
description: Prove DriveSalvage works by running every check CI runs, then installing and using the real app like an employee. Use after each meaningful change, before a commit, and before a release.
---

# Verify

Run everything from the repository root. Stop at the first failure, fix the cause, start again.
Never use a physical drive.

## 1. The checks CI runs

Steps 1 and 2 are independent of each other; run them side by side.

1. `cargo fmt --all --check`, then
   `cargo clippy --workspace --all-targets -- -D warnings`, then the same clippy with
   `--target x86_64-apple-darwin` and `--target aarch64-apple-darwin`.
2. `cargo test --workspace --release` with `__COMPAT_LAYER=RunAsInvoker` set. This includes
   the recovery tests on the disk images in `fixtures/out`. If that folder is missing, build
   it: `wsl -d Ubuntu -u root -- bash fixtures/make_fixtures.sh`.

If a fixture test was renamed, check the `--skip` names in `.github/workflows/ci.yml`.

## 2. Use the app

1. `cargo build --release -p salvage-gui -p salvage-cli`
2. `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/rehearse-windows.ps1`

It clicks through the installer, starts the app from the Finish page, recovers a disk image
and compares every file's SHA-256, then uninstalls. It must end with `PASSED`.

3. Open every picture in `target/rehearsal/work/*.png` and look: right icon, no cut-off or
   overlapping text, wording true for what happened. For a UI change, also open the changed
   screen with `target/release/DriveSalvage.exe <image>` and check it.

## 3. After a push

`gh run list --commit <sha>`: **CI** and **Package** must both be green. Package is the only
proof for the macOS app, for reading a drive directly, and for the real administrator
installer. Download its screenshots with `gh run download <id> -p '*-screenshots'` and look.

## 4. Report

Say what passed with the numbers, and what was not tested. Always untested by automation:
physical USB sticks and failing drives, the macOS password prompt for reading a drive, and
the security warnings a downloaded file triggers.
