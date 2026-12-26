use crate::fmt::parse_size;
use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "drivesalvage-cli",
    version,
    about = "Read-only data recovery for damaged drives (command-line interface)",
    long_about = "Read-only data recovery for damaged drives.\n\n\
        Nothing here writes to the source drive except `repair`, which refuses to run \
        unless you prove your data is already safe."
)]
pub struct Cli {
    /// Increase log detail (-v info, -vv debug, -vvv trace). RUST_LOG also works.
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List physical storage devices
    List {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Copy a failing device into an image file (resumable)
    Image(ImageArgs),
    /// Detect volumes and count recoverable files
    Scan(ScanArgs),
    /// List files found on a device or image
    Ls(LsArgs),
    /// Copy files from a device or image to a safe destination
    Recover(RecoverArgs),
    /// Check or reformat a device (writes to it; requires proof your data is safe)
    Repair(RepairArgs),
}

#[derive(Debug, Args)]
pub struct ImageArgs {
    /// Device path or id as shown by `list` (or `#N` for the index column)
    pub device: String,
    /// Image file to create or resume; a `.map` file is kept next to it
    pub image_file: PathBuf,
    /// Extra read attempts per bad sector in the final pass
    #[arg(long, default_value_t = 1)]
    pub retries: u32,
    /// Bytes per read in the first pass (e.g. 1048576, 512K, 1M)
    #[arg(long, value_parser = parse_chunk_size)]
    pub chunk_size: Option<u32>,
}

fn parse_chunk_size(s: &str) -> Result<u32, String> {
    let bytes = parse_size(s)?;
    if bytes == 0 {
        return Err("chunk size must be greater than zero".into());
    }
    u32::try_from(bytes).map_err(|_| "chunk size must be below 4 GiB".into())
}

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// Device path/id, or path of an existing image file
    pub source: String,
    /// Also search the whole surface for lost partitions (slow)
    #[arg(long)]
    pub deep: bool,
    /// Also carve files by signature, for destroyed filesystems (slow)
    #[arg(long)]
    pub carve: bool,
    /// With --carve: skip the space of files already listed on undamaged volumes (faster)
    #[arg(long, requires = "carve")]
    pub unlisted: bool,
    /// Machine-readable output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct LsArgs {
    /// Device path/id, or path of an existing image file
    pub source: String,
    /// Volume number as printed by `scan` (1-based); default all
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub volume: Option<u32>,
    /// Include deleted and orphaned entries (default: live entries only)
    #[arg(long)]
    pub deleted: bool,
    /// Only entries at or below this path
    #[arg(long)]
    pub path: Option<String>,
    /// Also search the whole surface for lost partitions (slow)
    #[arg(long)]
    pub deep: bool,
}

#[derive(Debug, Args)]
pub struct RecoverArgs {
    /// Device path/id, or path of an existing image file
    pub source: String,
    /// Destination folder; must not be on the source device
    pub dest_dir: PathBuf,
    /// Recover from this volume only (1-based); with no --path, takes its top-level entries
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub volume: Option<u32>,
    /// Recover entries at or below this path (repeatable)
    #[arg(long = "path")]
    pub paths: Vec<String>,
    /// Include deleted and orphaned entries
    #[arg(long)]
    pub deleted: bool,
    /// Scan by file signature and recover carved files too
    #[arg(long)]
    pub carve: bool,
    /// With --carve: skip the space of files already listed on undamaged volumes (faster)
    #[arg(long, requires = "carve")]
    pub unlisted: bool,
    /// Recover everything from every volume
    #[arg(long)]
    pub all: bool,
    /// Also search the whole surface for lost partitions (slow)
    #[arg(long)]
    pub deep: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FsChoice {
    Exfat,
    Fat32,
    Ntfs,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("action").required(true).args(["check", "reformat"])))]
pub struct RepairArgs {
    /// Device path or id as shown by `list`
    pub device: String,
    /// Run the OS filesystem check and fix errors
    #[arg(long)]
    pub check: bool,
    /// Erase the device and create one new volume (destroys all data)
    #[arg(long, value_enum, value_name = "FS")]
    pub reformat: Option<FsChoice>,
    /// Volume label for --reformat
    #[arg(long)]
    pub label: Option<String>,
    /// Complete image of this device, or a recovery report folder, proving your data is safe
    #[arg(long, value_name = "IMAGE_OR_REPORT_DIR", required = true)]
    pub i_have_recovered_my_data: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("drivesalvage-cli").chain(args.iter().copied()))
    }

    #[test]
    fn list_json() {
        let cli = parse(&["list", "--json"]).unwrap();
        assert!(matches!(cli.command, Command::List { json: true }));
    }

    #[test]
    fn verbose_is_global() {
        let cli = parse(&["list", "-vv"]).unwrap();
        assert_eq!(cli.verbose, 2);
    }

    #[test]
    fn image_options() {
        let cli = parse(&[
            "image",
            "disk2",
            "out.img",
            "--retries",
            "3",
            "--chunk-size",
            "64K",
        ])
        .unwrap();
        let Command::Image(a) = cli.command else {
            panic!("wrong command")
        };
        assert_eq!(a.retries, 3);
        assert_eq!(a.chunk_size, Some(65536));
    }

    #[test]
    fn rejects_zero_chunk() {
        assert!(parse(&["image", "d", "f", "--chunk-size", "0"]).is_err());
    }

    #[test]
    fn recover_repeatable_paths() {
        let cli = parse(&[
            "recover", "a.img", "out", "--path", "A", "--path", "B", "--volume", "2",
        ])
        .unwrap();
        let Command::Recover(a) = cli.command else {
            panic!("wrong command")
        };
        assert_eq!(a.paths, ["A", "B"]);
        assert_eq!(a.volume, Some(2));
    }

    #[test]
    fn volume_is_one_based() {
        assert!(parse(&["ls", "a.img", "--volume", "0"]).is_err());
    }

    #[test]
    fn repair_requires_action_and_proof() {
        assert!(parse(&["repair", "d", "--check"]).is_err());
        assert!(parse(&["repair", "d", "--i-have-recovered-my-data", "x.img"]).is_err());
        assert!(parse(&[
            "repair",
            "d",
            "--check",
            "--reformat",
            "ntfs",
            "--i-have-recovered-my-data",
            "x"
        ])
        .is_err());
        let cli = parse(&[
            "repair",
            "d",
            "--reformat",
            "exfat",
            "--label",
            "X",
            "--i-have-recovered-my-data",
            "x.img",
        ])
        .unwrap();
        let Command::Repair(a) = cli.command else {
            panic!("wrong command")
        };
        assert_eq!(a.reformat, Some(FsChoice::Exfat));
    }
}
