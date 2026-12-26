# Product

## Who it is for

Employees whose pen drive, SD card or external disk stopped opening, was formatted, or lost
files. They are worried, not technical, and will use this once or twice a year. IT staff use
the command line for the same work.

## The job

"Get my files back, without making it worse, and tell me honestly what I got."

## What must stay true

1. The drive is only read until the user's files are safe.
2. Every recovered file is checked against what was read, and reported as complete, needing
   attention, or not recovered. No file is called complete on a guess.
3. The next step is always one obvious button. Nobody needs to know what a partition is.
4. It works offline, and nothing leaves the computer.

## In scope

Windows 10/11 and macOS 11+. FAT12/16/32, exFAT and NTFS, lost partitions, and recovery by
file content for the formats listed in the [README](../README.md). Safety copies, recovery
to another disk, reports, and an optional last step to repair or erase the drive.

## Out of scope

Linux desktops, physically dead drives, encrypted volumes (BitLocker, FileVault), RAID,
APFS and HFS+ folders, phones without a drive letter, accounts, telemetry, auto-update.

## Good enough to release

The checks in `.claude/skills/verify/SKILL.md` pass, and the installed app recovers files
from a test disk on both systems.
