//! Copies selected files off the source, verifying every byte written.

mod naming;
mod report;

use crate::session::{FileRef, MountedVolume, Session};
use crate::Result;
use naming::{sanitize_component, utc_timestamp, UniquePaths};
use salvage_io::model::DeviceInfo;
use salvage_io::{BlockSource, CancelToken, EntryId, EntryState, SalvageError};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Machine-readable report written into every recovery folder.
pub const REPORT_JSON: &str = "DriveSalvage report.json";

#[derive(Debug, Clone)]
pub struct RecoverOptions {
    /// Recreate the original folder structure under the destination. Default true.
    pub preserve_structure: bool,
}

impl Default for RecoverOptions {
    fn default() -> Self {
        Self {
            preserve_structure: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FileStatus {
    /// Every byte was read from healthy sectors and verified after writing.
    Intact,
    /// Recovered, but `bad_bytes` of it came from unreadable sectors (zero-filled).
    Damaged { bad_bytes: u64 },
    /// Could not be recovered.
    Failed { reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveredFile {
    /// Where it was on the source, e.g. `Partition 1 - USB (FAT32)/Photos/a.jpg`.
    pub source: String,
    pub dest: Option<PathBuf>,
    pub size: u64,
    pub sha256: Option<String>,
    /// `None` for files found by deep scan.
    pub state: Option<EntryState>,
    pub status: FileStatus,
}

#[derive(Debug, Clone, Default)]
pub struct RecoveryProgress {
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryReport {
    /// The folder created for this run inside the chosen destination.
    pub dest_dir: PathBuf,
    pub files: Vec<RecoveredFile>,
    pub intact: u64,
    pub damaged: u64,
    pub failed: u64,
    pub bytes_written: u64,
    pub report_csv: PathBuf,
    pub report_html: PathBuf,
    /// False if cancelled or aborted part-way.
    pub completed: bool,
    /// Why the run stopped early, when `completed` is false.
    pub aborted_reason: Option<String>,
    /// The drive the files came from (directly or through its image). Recorded so that a
    /// report can later prove the drive's data was secured before it is repaired.
    pub source_device: Option<DeviceInfo>,
}

const DELETED_DIR: &str = "Deleted files";
const ORPHANED_DIR: &str = "Orphaned files";
const CARVED_DIR: &str = "Found by deep scan";
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const IO_BUF: usize = 1 << 20;

enum JobKind {
    Dir,
    File { volume: usize, id: EntryId },
    Carved { index: usize },
}

struct Job {
    kind: JobKind,
    source: String,
    rel_path: PathBuf,
    size: u64,
    state: Option<EntryState>,
    modified: Option<i64>,
}

pub(crate) fn run(
    session: &Session,
    selection: &[FileRef],
    dest: &Path,
    opts: &RecoverOptions,
    progress: &mut dyn FnMut(&RecoveryProgress),
    cancel: &CancelToken,
) -> Result<RecoveryReport> {
    let jobs = plan(session, selection, opts)?;
    let bytes_total: u64 = jobs.iter().map(|j| j.size).sum();
    crate::check_destination(dest, session.info().device.as_ref(), bytes_total)?;
    if let Some(image) = &session.info().image_path {
        refuse_if_inside(dest, image)?;
    }

    let run_dir = create_run_dir(dest)?;
    let mut state = RunState {
        files: Vec::with_capacity(jobs.len()),
        prog: RecoveryProgress {
            files_total: jobs
                .iter()
                .filter(|j| !matches!(j.kind, JobKind::Dir))
                .count() as u64,
            bytes_total,
            ..Default::default()
        },
        last_emit: Instant::now(),
    };
    progress(&state.prog);

    let mut aborted_reason = None;
    for job in &jobs {
        if cancel.is_cancelled() {
            aborted_reason = Some("Cancelled by user".to_string());
            break;
        }
        let target = run_dir.join(&job.rel_path);
        if let JobKind::Dir = job.kind {
            if let Err(e) = fs::create_dir_all(&target) {
                log::warn!("cannot create folder {}: {e}", target.display());
            }
            continue;
        }
        state.prog.current = job.source.clone();
        state.emit(progress, true);

        match recover_one(session, job, &target, &mut state, progress, cancel) {
            Ok(file) => state.files.push(file),
            Err(Failure::Cancelled) => {
                aborted_reason = Some("Cancelled by user".to_string());
                break;
            }
            Err(Failure::DestinationFull(msg)) => {
                state.files.push(failed(job, msg.clone()));
                aborted_reason = Some(format!("Destination ran out of space: {msg}"));
                break;
            }
            Err(Failure::File(msg)) => state.files.push(failed(job, msg)),
        }
        state.prog.files_done += 1;
        state.emit(progress, true);
    }

    let completed = aborted_reason.is_none();
    let count =
        |f: fn(&FileStatus) -> bool| state.files.iter().filter(|r| f(&r.status)).count() as u64;
    let mut report = RecoveryReport {
        intact: count(|s| matches!(s, FileStatus::Intact)),
        damaged: count(|s| matches!(s, FileStatus::Damaged { .. })),
        failed: count(|s| matches!(s, FileStatus::Failed { .. })),
        bytes_written: state
            .files
            .iter()
            .filter(|f| !matches!(f.status, FileStatus::Failed { .. }))
            .map(|f| f.size)
            .sum(),
        files: state.files,
        report_csv: run_dir.join("DriveSalvage report.csv"),
        report_html: run_dir.join("DriveSalvage report.html"),
        dest_dir: run_dir,
        completed,
        aborted_reason,
        source_device: session.info().device.clone(),
    };
    report::write_all(&mut report, session)?;
    Ok(report)
}

struct RunState {
    files: Vec<RecoveredFile>,
    prog: RecoveryProgress,
    last_emit: Instant,
}

impl RunState {
    fn emit(&mut self, progress: &mut dyn FnMut(&RecoveryProgress), force: bool) {
        if force || self.last_emit.elapsed() >= PROGRESS_INTERVAL {
            self.last_emit = Instant::now();
            progress(&self.prog);
        }
    }
}

enum Failure {
    Cancelled,
    DestinationFull(String),
    File(String),
}

fn failed(job: &Job, reason: String) -> RecoveredFile {
    RecoveredFile {
        source: job.source.clone(),
        dest: None,
        size: job.size,
        sha256: None,
        state: job.state,
        status: FileStatus::Failed { reason },
    }
}

fn recover_one(
    session: &Session,
    job: &Job,
    target: &Path,
    state: &mut RunState,
    progress: &mut dyn FnMut(&RecoveryProgress),
    cancel: &CancelToken,
) -> std::result::Result<RecoveredFile, Failure> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| dest_failure(&e, parent))?;
    }
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|e| dest_failure(&e, target))?;

    let bytes_before = state.prog.bytes_done;
    let mut writer = VerifyingWriter {
        inner: BufWriter::with_capacity(IO_BUF, file),
        hasher: Sha256::new(),
        written: 0,
        dest_error: None,
        on_bytes: &mut |n| {
            state.prog.bytes_done += n;
            state.emit(progress, false);
        },
    };
    let read_result = match &job.kind {
        JobKind::File { volume, id } => match session.volumes[*volume].reader.as_ref() {
            Some(reader) => {
                crate::session::guarded(|| reader.read_file(*id, &mut writer, cancel)).map(|_| ())
            }
            None => Err(SalvageError::Other("volume is not mounted".into())),
        },
        JobKind::Carved { index } => {
            let c = &session.carved()[*index];
            copy_range(
                session.source().as_ref(),
                c.offset,
                c.len,
                &mut writer,
                cancel,
            )
        }
        JobKind::Dir => Ok(()),
    };
    let (written, hash, dest_error, finish) = writer.finish();
    // Keep the progress total consistent even when a reader wrote less than announced.
    state.prog.bytes_done = bytes_before + job.size;

    let outcome = match (read_result, dest_error) {
        (_, Some(e)) => Err(dest_failure(&e, target)),
        (Err(SalvageError::Cancelled), _) => Err(Failure::Cancelled),
        (Err(e), _) => Err(Failure::File(e.to_string())),
        (Ok(()), None) => finish
            .map_err(|e| dest_failure(&e, target))
            .and_then(|file| set_mtime(&file, job.modified).map_err(|e| dest_failure(&e, target))),
    };
    if let Err(f) = outcome {
        remove_partial(target);
        return Err(f);
    }

    let on_disk = hash_file(target).map_err(|e| dest_failure(&e, target))?;
    if on_disk != hash {
        remove_partial(target);
        return Err(Failure::File(
            "verification failed: the copy on the destination differs from what was read".into(),
        ));
    }

    let bad_bytes = match job.kind {
        JobKind::File { volume, id } => session.volumes[volume].damaged_bytes(id),
        JobKind::Carved { index } => {
            let c = &session.carved()[index];
            session.bad_map().bad_bytes_in(c.offset, c.len)
        }
        JobKind::Dir => 0,
    };
    Ok(RecoveredFile {
        source: job.source.clone(),
        dest: Some(target.to_path_buf()),
        size: written,
        sha256: Some(hash),
        state: job.state,
        status: if bad_bytes > 0 {
            FileStatus::Damaged { bad_bytes }
        } else {
            FileStatus::Intact
        },
    })
}

fn dest_failure(e: &io::Error, path: &Path) -> Failure {
    let msg = format!("cannot write {}: {e}", path.display());
    // ERROR_DISK_FULL (112) / ENOSPC (28) map to StorageFull on current std, but older
    // targets report them as Other, so check the raw codes too.
    let full = e.kind() == io::ErrorKind::StorageFull
        || matches!(e.raw_os_error(), Some(code) if code == if cfg!(windows) { 112 } else { 28 });
    if full {
        Failure::DestinationFull(msg)
    } else {
        Failure::File(msg)
    }
}

fn remove_partial(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        if e.kind() != io::ErrorKind::NotFound {
            log::warn!("could not remove partial file {}: {e}", path.display());
        }
    }
}

fn set_mtime(file: &File, modified: Option<i64>) -> io::Result<()> {
    let Some(secs) = modified else { return Ok(()) };
    let Ok(secs) = u64::try_from(secs) else {
        return Ok(());
    };
    file.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(secs)))
}

fn copy_range(
    src: &dyn BlockSource,
    offset: u64,
    len: u64,
    out: &mut dyn Write,
    cancel: &CancelToken,
) -> Result<()> {
    let mut buf = vec![0u8; IO_BUF];
    let mut done = 0u64;
    while done < len {
        cancel.check()?;
        let n = (len - done).min(IO_BUF as u64) as usize;
        src.read_exact_at(offset + done, &mut buf[..n])
            .map_err(|e| SalvageError::IoAt {
                offset: offset + done,
                source: e,
            })?;
        out.write_all(&buf[..n])?;
        done += n as u64;
    }
    Ok(())
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; IO_BUF];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Hashes everything on its way to disk and remembers destination write errors, so a
/// failing destination can be told apart from a failing source.
struct VerifyingWriter<'a> {
    inner: BufWriter<File>,
    hasher: Sha256,
    written: u64,
    dest_error: Option<io::Error>,
    on_bytes: &'a mut dyn FnMut(u64),
}

impl VerifyingWriter<'_> {
    fn finish(self) -> (u64, String, Option<io::Error>, io::Result<File>) {
        let hash = hex::encode(self.hasher.finalize());
        let file = self
            .inner
            .into_inner()
            .map_err(|e| e.into_error())
            .and_then(|f| {
                f.sync_all()?;
                Ok(f)
            });
        (self.written, hash, self.dest_error, file)
    }
}

impl Write for VerifyingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.inner.write(buf) {
            Ok(n) => {
                self.hasher.update(&buf[..n]);
                self.written += n as u64;
                (self.on_bytes)(n as u64);
                Ok(n)
            }
            Err(e) => {
                let kind = e.kind();
                let msg = e.to_string();
                self.dest_error = Some(e);
                Err(io::Error::new(kind, msg))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn refuse_if_inside(dest: &Path, image: &Path) -> Result<()> {
    let dest = fs::canonicalize(dest)?;
    if let Ok(image) = fs::canonicalize(image) {
        if image == dest {
            return Err(SalvageError::Unsafe(
                "destination is the image file itself".into(),
            ));
        }
    }
    Ok(())
}

fn create_run_dir(dest: &Path) -> Result<PathBuf> {
    if !dest.is_dir() {
        return Err(SalvageError::Other(format!(
            "destination folder {} does not exist",
            dest.display()
        )));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let base = format!("DriveSalvage Recovery {}", utc_timestamp(now));
    for n in 1..1000 {
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base} ({n})")
        };
        let candidate = dest.join(name);
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(SalvageError::Other(format!(
                    "cannot create {}: {e}",
                    candidate.display()
                )))
            }
        }
    }
    Err(SalvageError::Other(
        "too many recovery folders with the same name".into(),
    ))
}

/// Expands the selection into an ordered job list with unique, OS-safe target paths.
fn plan(session: &Session, selection: &[FileRef], opts: &RecoverOptions) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();
    let mut seen: HashSet<FileRef> = HashSet::new();
    let mut paths = UniquePaths::default();

    for &sel in selection {
        match sel {
            FileRef::Entry { volume, id } => {
                let vol = session.volumes().get(volume).ok_or_else(|| {
                    SalvageError::Other(format!("volume {volume} does not exist"))
                })?;
                let mut stack = vec![id];
                while let Some(cur) = stack.pop() {
                    if !seen.insert(FileRef::Entry { volume, id: cur }) {
                        continue;
                    }
                    let Some(entry) = vol.entry(cur) else {
                        continue;
                    };
                    if entry.is_dir {
                        // Push in reverse so files come out in display order.
                        stack.extend(
                            vol.children(Some(cur))
                                .iter()
                                .rev()
                                .map(|&i| vol.entries()[i].id),
                        );
                    }
                    let rel = entry_rel_path(vol, cur, opts);
                    jobs.push(Job {
                        kind: if entry.is_dir {
                            JobKind::Dir
                        } else {
                            JobKind::File { volume, id: cur }
                        },
                        source: format!("{}/{}", vol.display_name(), vol.path_of(cur)),
                        rel_path: if entry.is_dir { rel } else { paths.claim(rel) },
                        size: if entry.is_dir { 0 } else { entry.size },
                        state: Some(entry.state),
                        modified: entry.modified,
                    });
                }
            }
            FileRef::Carved { index } => {
                if !seen.insert(sel) {
                    continue;
                }
                let c = session.carved().get(index).ok_or_else(|| {
                    SalvageError::Other(format!("deep-scan result {index} does not exist"))
                })?;
                let ext = sanitize_component(&c.extension);
                let rel = PathBuf::from(CARVED_DIR)
                    .join(&ext)
                    .join(format!("{ext}_{:012X}.{ext}", c.offset));
                jobs.push(Job {
                    kind: JobKind::Carved { index },
                    source: format!("Deep scan: {} at byte {}", c.extension, c.offset),
                    rel_path: paths.claim(rel),
                    size: c.len,
                    state: None,
                    modified: None,
                });
            }
        }
    }
    Ok(jobs)
}

fn entry_rel_path(vol: &MountedVolume, id: EntryId, opts: &RecoverOptions) -> PathBuf {
    let chain = vol.ancestry(id);
    let mut rel = PathBuf::from(sanitize_component(&vol.display_name()));
    if chain.iter().any(|e| e.state == EntryState::Deleted) {
        rel.push(DELETED_DIR);
    } else if chain.iter().any(|e| e.state == EntryState::Orphaned) {
        rel.push(ORPHANED_DIR);
    }
    if opts.preserve_structure {
        for e in &chain {
            rel.push(sanitize_component(&e.name));
        }
    } else if let Some(last) = chain.last() {
        rel.push(sanitize_component(&last.name));
    }
    rel
}
