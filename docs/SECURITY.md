# Security and safety

## Rules that are never broken

1. **Never write to the source drive.** The one exception is step 6, "Fix the drive", which
   the user starts deliberately after their files are safe.
2. **Never test on a physical drive without the owner's permission.** Tests use generated
   disk images and virtual disks.

## What we protect

The user's only copy of their files, the other disks in the computer, and the computer
itself, because the Windows app runs as administrator.

## Threats and what stops them

| Threat | Protection |
|---|---|
| A bug writes to the damaged drive | `BlockSource` has no write method. Drives are opened read-only (`GENERIC_READ`; `authopen` without `-w`). `tests/no_write_access.rs` fails the build if device code asks for write access |
| Recovered files are saved onto the damaged drive | `check_destination` refuses a folder on the source drive |
| The drive is erased too early | `RepairAuthorization` exists only after a finished recovery or a complete safety copy of that same drive. The drive is listed again and must still match just before the tool runs. The system disk is always refused |
| A disconnected drive looks like a finished copy | "Device gone" is a separate error that stops the copy and leaves it resumable |
| A crafted drive attacks the parsers | All parsing is safe Rust with bounds checks and bounded loops, and is tested on randomly corrupted disks. `unsafe` is limited to operating-system calls |
| A crafted file name escapes the recovery folder | `recover/naming.rs` cleans each name part and never overwrites a file |
| A crafted picture attacks the preview | Size and memory limits, decoded in a separate worker thread |
| Recovered malware | It is copied like any other file and never opened by DriveSalvage. The computer's antivirus still applies |
| A fake `powershell.exe` or `diskpart` | System tools are started by full path |
| A tampered or fake update | The address is fixed in the app and only HTTPS is accepted. The installer must match `SHA256SUMS.txt`, and waits in the app's own folder, where other programs cannot swap it. This is as safe as the download page itself: someone who can publish a release there can also publish an update |
| An update overwrites lost files or stops a rescue | Updating is refused while a drive or image is open, and the installer never closes another DriveSalvage window |
| A tampered download | `SHA256SUMS.txt` on the release page. Releases are not signed yet, which is the largest open risk: users must click past a warning. See [RELEASING.md](RELEASING.md) |

## Privacy

No accounts or telemetry. The app uses the internet only when someone clicks "Check for
updates": it then asks GitHub for the newest version and sends nothing about the user, the
computer or their files. GitHub sees the internet address, as with any web page. Logs stay on the computer and can contain drive
names and file paths, as does the report the command-line tool writes. Treat both as
confidential.

## Reporting a problem

Use GitHub's private vulnerability reporting on the repository's **Security** tab. Do not
attach a disk image or a report with real file names.
