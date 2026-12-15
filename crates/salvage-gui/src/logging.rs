//! File logging with simple rotation (newest five files are kept).

use crate::{format, platform};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const KEEP_FILES: usize = 5;
const FILE_PREFIX: &str = "DriveSalvage-";

/// Writes to the log file and, in debug builds, to stderr.
struct Tee {
    file: Arc<Mutex<File>>,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if cfg!(debug_assertions) {
            let _ = io::stderr().write_all(buf);
        }
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.flush()
    }
}

fn prune_old_logs(dir: &PathBuf) {
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut logs: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(FILE_PREFIX) && n.ends_with(".log"))
        })
        .collect();
    // Names embed a sortable timestamp, so lexical order is chronological.
    logs.sort();
    let excess = logs.len().saturating_sub(KEEP_FILES);
    for old in logs.into_iter().take(excess) {
        if let Err(e) = fs::remove_file(&old) {
            eprintln!("could not remove old log {}: {e}", old.display());
        }
    }
}

/// Initialises the global logger. Returns the log file path when file logging works.
/// Failure to create the file is not fatal: the app falls back to stderr only.
pub fn init() -> Option<PathBuf> {
    let level = if cfg!(debug_assertions) {
        "debug"
    } else {
        "info"
    };
    // Our crates at `level`; the GPU and windowing stack only when something is wrong.
    let filter = [
        "DriveSalvage",
        "salvage_core",
        "salvage_device",
        "salvage_fat",
        "salvage_ntfs",
        "salvage_scan",
        "salvage_io",
    ]
    .iter()
    .fold("warn".to_owned(), |acc, krate| {
        format!("{acc},{krate}={level}")
    });
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter));

    let mut path_out = None;
    if let Some(dir) = platform::log_dir() {
        match fs::create_dir_all(&dir) {
            Ok(()) => {
                // Keep one slot free for the file about to be created.
                prune_old_logs(&dir);
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let path = dir.join(format!("{FILE_PREFIX}{}.log", format::file_stamp(now)));
                match File::create(&path) {
                    Ok(file) => {
                        builder.target(env_logger::Target::Pipe(Box::new(Tee {
                            file: Arc::new(Mutex::new(file)),
                        })));
                        path_out = Some(path);
                        prune_old_logs(&dir);
                    }
                    Err(e) => eprintln!("could not create log file {}: {e}", path.display()),
                }
            }
            Err(e) => eprintln!("could not create log folder {}: {e}", dir.display()),
        }
    }
    if builder.try_init().is_err() {
        eprintln!("logger was already initialised");
    }

    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
        eprintln!("panic: {info}");
    }));
    path_out
}
