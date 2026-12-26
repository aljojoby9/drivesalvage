# DriveSalvage

Free file recovery for damaged pen drives, SD cards, HDDs and SSDs on Windows and macOS.

DriveSalvage never writes to the drive you are recovering from. It reads the drive,
optionally makes a sector-by-sector safety copy first, and copies your files to a
*different* disk, checking every copied file against what was read from the drive with SHA-256.
Repairing or erasing the drive is a separate, optional last step. It unlocks only after
your files are safe.

## What it can and cannot do

| Situation | Result |
|---|---|
| Drive asks to be formatted, shows as RAW, or won't open | Files are usually fully recoverable (FAT12/16/32, exFAT, NTFS; backup boot sectors and mirror tables are used automatically) |
| Partition table damaged or deleted (MBR, GPT) | Partitions are found again by scanning for filesystems |
| Recently deleted files | Recovered when their space has not been reused (best effort; FAT loses the first letter of short names) |
| Drive was quick-formatted | Deep scan finds photos, documents, archives, audio and video by their content (names and folders are lost) |
| Bad sectors | Unreadable areas are skipped and retried; affected files are marked **Damaged** and listed after recovery |
| Drive unplugged or drops out part-way | The scan keeps what it found and a safety copy can be resumed; missing data is never counted as a bad sector |
| Physically dead drive (not detected, clicking) | No software can help; a professional lab is needed |

Files found through the filesystem come back with their original names, folders and
bytes. Deep scan recognises files by their content and saves each one in its own format
with the matching extension:

| Kind | Formats |
|---|---|
| Photos and artwork | JPEG, PNG, GIF, BMP, TIFF, WebP, HEIC/HEIF, AVIF, PSD |
| Camera RAW | CR2, CR3, NEF, ARW, DNG, ORF, PEF, SRW, DCR, 3FR, IIQ, RAF |
| Video | MP4, MOV, M4V, 3GP, AVI, MKV, WebM, OGV |
| Audio | MP3, WAV, M4A, FLAC, OGG, Opus |
| Documents | PDF, DOCX, XLSX, PPTX, DOC, XLS, PPT, MSG, ODT, ODS, ODP, EPUB |
| Archives and data | ZIP, 7z, RAR, JAR, APK, SQLite |

The file list marks a file "Size estimated", and recovery reports it as **Check**, when its
content does not prove where it ends. `Thumbs.db` picture caches are named
"Windows thumbnails". Plain-text files carry no signature and can only
be recovered through the filesystem.

Deep scan reads the drive once, and leaves out files already listed with their real
names. Photos and videos that record when they were taken get that date in front of
their name.

It takes about as long as reading the whole drive. On a healthy drive that is nearly full,
**Faster: skip the space of files already found** reads only the rest. Leave it off when the
drive is damaged or was formatted: its file list can then be wrong, and files could be
missed.

Deleted files need more care, because their space may have been reused. The file list
says so: **Overwritten** or **Partly overwritten** when other files now occupy the space,
and **uncertain** when the drive no longer records where the file was. After recovery, an
uncertain file is reported as **Check**: open it before relying on it.

No recovery tool can promise 100%: bytes on sectors that physically cannot be read are
gone. What DriveSalvage does guarantee is that it never makes things worse, and that
it tells you exactly which files came back complete.

## Using it

1. **Install** from the [latest release](https://github.com/aljojoby9/drivesalvage/releases/latest). Windows: run `DriveSalvage-Setup-<version>-x64.exe`. macOS: open the
   `.dmg` and drag DriveSalvage to Applications.
2. **Choose source.** Pick the drive, or a disk image you saved earlier. On Windows the
   app runs as administrator, which raw disk access requires. On macOS you are asked for
   your password when the drive is opened.
3. **Protect (recommended for failing drives).** Make a safety copy on another disk. It
   can be paused and resumed. Everything after this works from the copy.
4. **Scan.** A quick scan reads the folders. Use **Deep scan** for formatted drives or
   when nothing is found. For files deleted by mistake from a healthy, nearly full drive,
   also tick **Faster**.
5. **Select files** (click a picture's name to preview it) and **Recover** them to a folder on a different disk.
   Files that need a closer look are listed on screen.
6. **Fix the drive (optional).** Run the system's disk check, or erase and reformat.
   This step is the only one that changes the drive.

**Updating:** click **Check for updates** at the bottom left. DriveSalvage downloads the new
version, checks it, installs it and restarts. It never looks for updates by itself. Versions
up to 0.3.0 do not have this button; install the next one from the download page.

Logs are in `%LOCALAPPDATA%\DriveSalvage\logs` (Windows) or
`~/Library/Logs/DriveSalvage` (macOS). *About → Open log folder* opens them.

### Command line

`drivesalvage-cli` is installed next to the app, for IT staff and scripting:

```
drivesalvage-cli list
drivesalvage-cli image 2 D:\rescue\stick.img
drivesalvage-cli scan D:\rescue\stick.img --deep
drivesalvage-cli scan D:\rescue\stick.img --deep --carve --unlisted
drivesalvage-cli recover D:\rescue\stick.img E:\recovered --all
drivesalvage-cli repair 2 --check --i-have-recovered-my-data "E:\recovered\DriveSalvage Recovery <date>"
```

`--deep` looks for lost partitions, `--carve` finds files by their content, and
`--unlisted` makes `--carve` skip the space of files already found.

`repair` refuses to run unless it is given a complete image of that exact drive or a
finished recovery folder made from it, and it asks you to type the drive's model name.

## How long it takes

The drive sets the pace. Reading a whole 64 GB stick at 100 MB/s takes about 11 minutes,
and a deep scan takes little longer than that. Damaged drives can be much slower.

Measured with simulated healthy drives on one Windows laptop:

| Job | 0.2.1 | 0.3.0 |
|---|---|---|
| Deep scan of 1.4 GB at 400 MB/s | 5.7 s | 4.1 s |
| Memory used by that scan | 80 MB | 27 MB |
| Recover 2,000 small photos | 4.2 s | 2.5 s |
| Safety copy of 2 GB at 400 MB/s | 7.2 s | 6.0 s |
| Open a volume with 300,000 files | 3.6 s | 0.5 s |

With **Faster**, a deep scan of a 609 MB stick that is 75% full took 1.8 s instead of 6.4 s.
The app's window itself needs about 250 MB of memory.

## Security warnings on first launch

Until releases are code-signed (see [docs/RELEASING.md](docs/RELEASING.md)):

- **Windows** shows "Windows protected your PC". Click **More info → Run anyway**.
- **macOS** says it could not verify the app. Click **Done**, then open *System Settings →
  Privacy & Security*, scroll down and click **Open Anyway**.

Signed releases do not show these warnings.

## Requirements

- Windows 10 or 11 (64-bit), or macOS 11 Big Sur or later (Intel or Apple silicon).
- Administrator rights on Windows; an administrator password on macOS.
- A second disk with enough free space for the recovered files (and for the safety copy,
  which is the size of the whole drive).
- Graphics: DirectX 12 on Windows (on virtual machines and Remote Desktop, Windows'
  built-in software renderer is used) or Metal on macOS.

## Development

Rust workspace (pinned toolchain in CI: 1.100).

| Crate | Purpose |
|---|---|
| `salvage-io` | Read-only block sources, bad-sector map, shared types |
| `salvage-device` | Device listing, raw read-only access, imaging, destination safety checks, repair commands (Windows, macOS) |
| `salvage-fat`, `salvage-ntfs` | Filesystem readers that tolerate damage |
| `salvage-scan` | Partition detection (MBR/GPT/backup GPT/signature scan) and file carving |
| `salvage-core` | Sessions, recovery with verification, reports, repair authorization: the API the apps use |
| `salvage-gui` | The DriveSalvage app (egui) |
| `salvage-cli` | `drivesalvage-cli` |

```
cargo test --workspace --release
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p salvage-gui -- path\to\disk.img     # opens an image directly
cargo run --release -p salvage-core --example bench    # speed and memory of the slow jobs
```

The recovery acceptance tests run against generated disk images (FAT12/16/32, exFAT,
NTFS, MBR/GPT, deliberately corrupted variants, and a carving corpus). Generate them on
Linux or WSL as root:

```
wsl -d Ubuntu -u root -- bash fixtures/make_fixtures.sh
```

After changing a dependency, run `python scripts/third_party_notices.py`; CI fails when the
list of licences is out of date.

Releases: see [docs/RELEASING.md](docs/RELEASING.md).

## License

[MIT](LICENSE). The open-source software inside DriveSalvage is listed in
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
