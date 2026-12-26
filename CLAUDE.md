# DriveSalvage

Read-only file recovery for damaged drives: a Rust workspace with an egui app, a CLI, a
Windows installer and a macOS disk image. Users are employees with no technical background.

## Never

- Never write to the drive being recovered, and never weaken a check that protects it.
- Never test on a physical drive without asking the owner. Use `fixtures/out/*.img` or a
  virtual disk. Never run `repair` against a physical drive.
- Never commit, push, tag or publish without asking once first.

Why, and what enforces it: [docs/SECURITY.md](docs/SECURITY.md).

## Commands

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --release                 # needs fixtures/out
cargo run -p salvage-gui -- path\to\disk.img
.\scripts\build-windows.ps1                      # dist\DriveSalvage-Setup-<version>-x64.exe
.\scripts\rehearse-windows.ps1                   # install and use the app, no admin needed
cargo run --release -p salvage-core --example bench
```

On Windows without administrator rights, set `__COMPAT_LAYER=RunAsInvoker` before running
the app or the GUI tests; the manifest demands elevation otherwise (error 740).
Regenerate `fixtures/out` with `wsl -d Ubuntu -u root -- bash fixtures/make_fixtures.sh`.
To prove a change works, follow `.claude/skills/verify/SKILL.md`.

## Structure

Dependencies point downwards only.

- `salvage-gui`, `salvage-cli`: front ends. They call `salvage-core` and nothing below it.
- `salvage-core`: sessions, recovery with verification, reports, repair authorization.
- `salvage-device`: drive listing, raw reads, imaging, destination checks, OS repair tools.
  `windows.rs` and `macos.rs` hold all platform calls; `parse_*.rs` is testable anywhere.
- `salvage-scan` (partitions, carving), `salvage-fat`, `salvage-ntfs`: parsers.
- `salvage-io`: `BlockSource`, which has no write method, plus the bad-sector map.

GUI steps live in `crates/salvage-gui/src/steps/`, one file per step, each with its own
`State`. Slow work runs in `tasks.rs` workers, never on the UI thread.

## Conventions

- Bytes from a drive are hostile: check bounds, bound every loop, never `unwrap` on them.
- Errors are `SalvageError`; user-facing wording is in `salvage-gui/src/error.rs`.
- A result is only "intact" when that is proven. If unsure, say so to the user.
- Hand-painted widgets need `widget_info`, for screen readers and for the smoke tests.
- Comments explain why, not what. Product and visual rules: [docs/PRODUCT.md](docs/PRODUCT.md),
  [docs/DESIGN.md](docs/DESIGN.md). Releases: [docs/RELEASING.md](docs/RELEASING.md).

## Lessons

- CI skips fixture tests by name on Windows and macOS. Renaming one means editing `ci.yml`.
- "Device gone" and "bad sector" are different errors. Mixing them once made an unfinished
  safety copy look complete, which unlocks erasing.
- Listing drives on Windows starts PowerShell and takes seconds. Poll `device_signature()`.
- Windows clears the high half of a deleted FAT32 file's start cluster; see `lost_high.rs`.
- Tests did not catch a wrong title-bar icon or misleading wording. Look at the screenshots.
- Screenshots must capture only DriveSalvage's windows, never the whole screen.
