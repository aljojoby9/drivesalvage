//! Copies selected files off the source, verifying every byte written.

mod naming;
mod report;

use crate::session::{FileRef, MountedVolume, Session};
use crate::Result;
use naming::{sanitize_component, utc_timestamp, UniquePaths};
use salvage_io::model::{CarvedFile, CarvedKind, DeviceInfo};
use salvage_io::{BlockSource, CancelToken, EntryId, EntryState, SalvageError};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Machine-readable report, written with the others when a report is asked for.
pub const REPORT_JSON: &str = "DriveSalvage report.json";

#[derive(Debug, Clone)]
pub struct RecoverOptions {
    /// Recreate the original folder structure under the destination. Default true.
    pub preserve_structure: bool,
    /// Also write a report next to the files. Default false.
    pub write_report: bool,
}

impl Default for RecoverOptions {
    fn default() -> Self {
        Self {
            preserve_structure: true,
            write_report: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FileStatus {
    /// Every byte was read from healthy sectors and verified after writing.
    Intact,
    /// Recovered, but parts of it are not the original data.
    Damaged {
        /// On unreadable sectors; filled with zeros.
        unreadable: u64,
        /// In space that other files have used since this one was deleted.
        overwritten: u64,
        /// The filesystem lost track of where these were; filled with zeros.
        missing: u64,
    },
    /// Every byte was read, but something about the file is a guess, so its content has to be
    /// checked by opening it.
    Unconfirmed(Doubt),
    /// Could not be recovered.
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Doubt {
    /// The filesystem no longer says for certain where the file was.
    Location,
    /// Found by its content, which does not prove where the file ends.
    Length,
}

impl FileStatus {
    /// What is wrong with the file, in words. Empty for intact files. `size` formats bytes.
    pub fn problem(&self, size: impl Fn(u64) -> String) -> String {
        match self {
            FileStatus::Intact => String::new(),
            FileStatus::Damaged {
                unreadable,
                overwritten,
                missing,
            } => [
                (*unreadable, "unreadable"),
                (*overwritten, "overwritten by newer files"),
                (*missing, "no longer locatable"),
            ]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{} {what}", size(*n)))
            .collect::<Vec<_>>()
            .join(", "),
            FileStatus::Unconfirmed(Doubt::Location) => {
                "its location is partly a guess; open it to check".into()
            }
            FileStatus::Unconfirmed(Doubt::Length) => {
                "part of it may be missing; open it to check".into()
            }
            FileStatus::Failed { reason } => reason.clone(),
        }
    }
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
    /// Damaged or unconfirmed: recovered, but worth a look.
    pub damaged: u64,
    pub failed: u64,
    pub bytes_written: u64,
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
/// Buffers for data that is read but not yet written, shared by all files.
const BUFFERS: usize = 8;
const BUFFER: usize = 512 << 10;
/// More parallel flushes than this do not help and would thrash a hard disk.
const MAX_WRITERS: usize = 8;
const VERIFY_BUF: usize = 256 << 10;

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

    // One thread reads the source, which is all a struggling drive can take, while others
    // write, flush and re-check. Reading would otherwise wait for every write, and with many
    // small files, waiting for each flush in turn would take most of the time.
    let workers = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(2, MAX_WRITERS);
    let (job_tx, job_rx) = sync_channel::<Incoming>(workers * 2);
    let job_rx = Mutex::new(job_rx);
    let (done_tx, done_rx) = channel::<(usize, std::result::Result<RecoveredFile, Failure>)>();
    let (empty_tx, empty_rx) = channel::<Vec<u8>>();
    for _ in 0..BUFFERS {
        // The receiver is in this function, so this cannot fail.
        let _ = empty_tx.send(Vec::new());
    }
    let mut results: Vec<(usize, RecoveredFile)> = Vec::with_capacity(jobs.len());
    let mut aborted_reason: Option<String> = None;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (done_tx, empty_tx) = (done_tx.clone(), empty_tx.clone());
            let job_rx = &job_rx;
            scope.spawn(move || {
                let mut scratch = vec![0u8; VERIFY_BUF];
                loop {
                    let next = job_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(incoming) = next else { break };
                    let index = incoming.index;
                    let outcome = save_file(incoming, &empty_tx, &mut scratch);
                    if done_tx.send((index, outcome)).is_err() {
                        break;
                    }
                }
            });
        }
        drop((done_tx, empty_tx));

        let mut settle = |index: usize,
                          outcome: std::result::Result<RecoveredFile, Failure>,
                          state: &mut RunState,
                          aborted: &mut Option<String>| {
            let file = match outcome {
                Ok(file) => file,
                Err(Failure::File(msg)) => failed(&jobs[index], msg),
                Err(Failure::DestinationFull(msg)) => {
                    aborted.get_or_insert(format!("Destination ran out of space: {msg}"));
                    failed(&jobs[index], msg)
                }
                Err(Failure::SourceLost) => {
                    aborted.get_or_insert(SalvageError::Disconnected.to_string());
                    failed(&jobs[index], SalvageError::Disconnected.to_string())
                }
                Err(Failure::Cancelled) => {
                    aborted.get_or_insert("Cancelled by user".to_string());
                    return;
                }
            };
            state.prog.files_done += 1;
            results.push((index, file));
        };

        for job in jobs.iter().filter(|j| matches!(j.kind, JobKind::Dir)) {
            let target = run_dir.join(&job.rel_path);
            if let Err(e) = fs::create_dir_all(&target) {
                log::warn!("cannot create folder {}: {e}", target.display());
            }
        }
        for index in reading_order(session, &jobs) {
            let job = &jobs[index];
            if cancel.is_cancelled() {
                aborted_reason.get_or_insert("Cancelled by user".to_string());
            }
            if aborted_reason.is_some() {
                break;
            }
            state.prog.current = job.source.clone();
            state.emit(progress, false);
            let (pieces_tx, pieces_rx) = channel();
            let failed = Arc::new(AtomicBool::new(false));
            // The workers outlive this loop, so the channel cannot be closed here.
            let _ = job_tx.send(Incoming {
                index,
                target: run_dir.join(&job.rel_path),
                modified: job.modified,
                pieces: pieces_rx,
                failed: failed.clone(),
            });
            let pipe = Pipe {
                empty: &empty_rx,
                pieces: pieces_tx,
                failed,
            };
            match read_file(session, job, pipe, &mut state, progress, cancel) {
                Some(Failure::Cancelled) => {
                    aborted_reason.get_or_insert("Cancelled by user".to_string());
                }
                Some(Failure::SourceLost) => {
                    aborted_reason.get_or_insert(SalvageError::Disconnected.to_string());
                }
                _ => {}
            }
            while let Ok((index, outcome)) = done_rx.try_recv() {
                settle(index, outcome, &mut state, &mut aborted_reason);
            }
        }
        drop(job_tx);
        for (index, outcome) in done_rx.iter() {
            settle(index, outcome, &mut state, &mut aborted_reason);
            state.emit(progress, false);
        }
    });
    results.sort_by_key(|(index, _)| *index);
    let files: Vec<RecoveredFile> = results.into_iter().map(|(_, f)| f).collect();
    state.emit(progress, true);

    let completed = aborted_reason.is_none();
    let count = |f: fn(&FileStatus) -> bool| files.iter().filter(|r| f(&r.status)).count() as u64;
    let report = RecoveryReport {
        intact: count(|s| matches!(s, FileStatus::Intact)),
        damaged: count(|s| matches!(s, FileStatus::Damaged { .. } | FileStatus::Unconfirmed(_))),
        failed: count(|s| matches!(s, FileStatus::Failed { .. })),
        bytes_written: files
            .iter()
            .filter(|f| !matches!(f.status, FileStatus::Failed { .. }))
            .map(|f| f.size)
            .sum(),
        files,
        dest_dir: run_dir,
        completed,
        aborted_reason,
        source_device: session.info().device.clone(),
    };
    if opts.write_report {
        report::write_all(&report, session)?;
    }
    Ok(report)
}

struct RunState {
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

#[derive(Debug, Clone)]
enum Failure {
    Cancelled,
    DestinationFull(String),
    SourceLost,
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

/// Files in the order they lie on the drive, so that a hard disk does not have to seek back
/// and forth between them.
fn reading_order(session: &Session, jobs: &[Job]) -> Vec<usize> {
    let position = |i: &usize| match jobs[*i].kind {
        JobKind::File { volume, id } => {
            let v = &session.volumes[volume];
            let start = v.entry(id).and_then(|e| e.extents.first());
            v.detected.offset + start.map_or(0, |x| x.offset)
        }
        JobKind::Carved { index } => session.carved()[index].offset,
        JobKind::Dir => 0,
    };
    let mut order: Vec<usize> = (0..jobs.len())
        .filter(|&i| !matches!(jobs[i].kind, JobKind::Dir))
        .collect();
    order.sort_by_cached_key(position);
    order
}

/// A file on its way from the reading thread to the one that writes it.
struct Incoming {
    index: usize,
    target: PathBuf,
    modified: Option<i64>,
    pieces: Receiver<Piece>,
    /// Set when the file cannot be written, so that nobody goes on reading it.
    failed: Arc<AtomicBool>,
}

/// The reading side of an [`Incoming`].
struct Pipe<'a> {
    empty: &'a Receiver<Vec<u8>>,
    pieces: Sender<Piece>,
    failed: Arc<AtomicBool>,
}

enum Piece {
    Data(Vec<u8>),
    /// Everything was read. Size and hash are filled in by the writer.
    Whole(Box<RecoveredFile>),
    Abandoned(Failure),
}

/// Reads one file into `pipe` and says how it ended. The writing thread reports the outcome.
fn read_file(
    session: &Session,
    job: &Job,
    pipe: Pipe,
    state: &mut RunState,
    progress: &mut dyn FnMut(&RecoveryProgress),
    cancel: &CancelToken,
) -> Option<Failure> {
    let bytes_before = state.prog.bytes_done;
    let mut feeder = Feeder {
        buf: None,
        pipe,
        on_bytes: &mut |n| {
            state.prog.bytes_done += n;
            state.emit(progress, false);
        },
    };
    let read = match &job.kind {
        JobKind::File { volume, id } => match session.volumes[*volume].reader.as_ref() {
            Some(reader) => {
                crate::session::guarded(|| reader.read_file(*id, &mut feeder, cancel)).map(|_| ())
            }
            None => Err(SalvageError::Other("volume is not mounted".into())),
        },
        JobKind::Carved { index } => {
            let c = &session.carved()[*index];
            copy_range(
                session.source().as_ref(),
                c.offset,
                c.len,
                &mut feeder,
                cancel,
            )
        }
        JobKind::Dir => Ok(()),
    };
    let failure = match read {
        Ok(()) => None,
        Err(SalvageError::Cancelled) => Some(Failure::Cancelled),
        Err(_) if session.check_connected().is_err() => Some(Failure::SourceLost),
        Err(e) => Some(Failure::File(e.to_string())),
    };
    feeder.finish(match &failure {
        None => Piece::Whole(Box::new(RecoveredFile {
            source: job.source.clone(),
            dest: None,
            size: 0,
            sha256: None,
            state: job.state,
            status: status_of(session, &job.kind),
        })),
        Some(f) => Piece::Abandoned(f.clone()),
    });
    // Keep the progress total consistent even when a reader wrote less than announced.
    state.prog.bytes_done = bytes_before + job.size;
    failure
}

fn status_of(session: &Session, kind: &JobKind) -> FileStatus {
    let (unreadable, overwritten, missing, doubt) = match *kind {
        JobKind::File { volume, id } => {
            let v = &session.volumes[volume];
            (
                v.damaged_bytes(id),
                v.overwritten_bytes(id),
                v.missing_bytes(id),
                v.entry(id)
                    .filter(|e| e.location_uncertain)
                    .map(|_| Doubt::Location),
            )
        }
        JobKind::Carved { index } => {
            let c = &session.carved()[index];
            (
                session.bad_map().bad_bytes_in(c.offset, c.len),
                0,
                0,
                (!c.exact_length).then_some(Doubt::Length),
            )
        }
        JobKind::Dir => (0, 0, 0, None),
    };
    if unreadable + overwritten + missing > 0 {
        FileStatus::Damaged {
            unreadable,
            overwritten,
            missing,
        }
    } else if let Some(doubt) = doubt {
        FileStatus::Unconfirmed(doubt)
    } else {
        FileStatus::Intact
    }
}

/// Writes a file as its pieces arrive, makes it durable and proves that the copy holds what
/// was read. Takes every piece even after a failure, because the buffers are needed again.
fn save_file(
    incoming: Incoming,
    empty: &Sender<Vec<u8>>,
    scratch: &mut [u8],
) -> std::result::Result<RecoveredFile, Failure> {
    let target = &incoming.target;
    let created = target
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| File::options().write(true).create_new(true).open(target));
    let exists = created.is_ok();
    let mut file = created.map_err(|e| dest_failure(&e, target));
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut end = Piece::Abandoned(Failure::File("reading stopped unexpectedly".into()));
    for piece in &incoming.pieces {
        let Piece::Data(mut data) = piece else {
            end = piece;
            break;
        };
        if let Ok(f) = &mut file {
            match f.write_all(&data) {
                Ok(()) => {
                    hasher.update(&data);
                    size += data.len() as u64;
                }
                Err(e) => file = Err(dest_failure(&e, target)),
            }
        }
        if file.is_err() {
            incoming.failed.store(true, Ordering::Relaxed);
        }
        data.clear();
        // Fails only when reading is over and no more buffers are needed.
        let _ = empty.send(data);
    }

    let outcome = file.and_then(|file| {
        let result = match end {
            Piece::Whole(result) => *result,
            Piece::Abandoned(why) => return Err(why),
            Piece::Data(_) => unreachable!("data never ends a file"),
        };
        let hash = hex::encode(hasher.finalize());
        let on_disk = set_mtime(&file, incoming.modified)
            .and_then(|()| file.sync_all())
            .and_then(|()| {
                drop(file);
                hash_file(target, scratch)
            })
            .map_err(|e| dest_failure(&e, target))?;
        if on_disk != hash {
            return Err(Failure::File(
                "verification failed: the copy on the destination differs from what was read"
                    .into(),
            ));
        }
        Ok(RecoveredFile {
            dest: Some(target.clone()),
            size,
            sha256: Some(hash),
            ..result
        })
    });
    if outcome.is_err() && exists {
        remove_partial(target);
    }
    outcome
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

pub(crate) fn copy_range(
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

fn hash_file(path: &Path, buf: &mut [u8]) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    loop {
        let n = file.read(buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Collects what a reader writes into buffers and passes full ones to the writing thread.
struct Feeder<'a> {
    buf: Option<Vec<u8>>,
    pipe: Pipe<'a>,
    on_bytes: &'a mut dyn FnMut(u64),
}

impl Feeder<'_> {
    fn finish(self, end: Piece) {
        // Sending fails only if the writing thread panicked, which ends the whole run.
        if let Some(rest) = self.buf {
            let _ = self.pipe.pieces.send(Piece::Data(rest));
        }
        let _ = self.pipe.pieces.send(end);
    }
}

impl Write for Feeder<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.pipe.failed.load(Ordering::Relaxed) {
            return Err(io::Error::other("the destination cannot be written"));
        }
        let stopped = || io::Error::other("writing stopped unexpectedly");
        let mut buf = match self.buf.take() {
            Some(buf) => buf,
            None => self.pipe.empty.recv().map_err(|_| stopped())?,
        };
        let n = data.len().min(BUFFER - buf.len());
        if buf.capacity() < BUFFER {
            buf.reserve_exact(BUFFER - buf.len());
        }
        buf.extend_from_slice(&data[..n]);
        if buf.len() == BUFFER {
            self.pipe
                .pieces
                .send(Piece::Data(buf))
                .map_err(|_| stopped())?;
        } else {
            self.buf = Some(buf);
        }
        (self.on_bytes)(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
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
                let kind = sanitize_component(carved_label(c));
                let rel = PathBuf::from(CARVED_DIR)
                    .join(&kind)
                    .join(sanitize_component(&carved_name(c)));
                jobs.push(Job {
                    kind: JobKind::Carved { index },
                    source: format!("Deep scan: {}", carved_name(c)),
                    rel_path: paths.claim(rel),
                    size: c.len,
                    state: None,
                    modified: c.taken,
                });
            }
        }
    }
    Ok(jobs)
}

/// What a file found by content is, for people: its extension, unless that says too little.
pub fn carved_label(c: &CarvedFile) -> &str {
    match (c.kind, c.extension.as_str()) {
        (CarvedKind::OleCompound, "db") => "Windows thumbnails",
        (_, ext) => ext,
    }
}

/// Name given to a file found by content: the date it was taken, when known, so photos sort
/// into order, then its position on the drive, which is unique.
pub fn carved_name(c: &CarvedFile) -> String {
    let (label, ext) = (carved_label(c), &c.extension);
    match c.taken {
        // Cameras record local time, so the "UTC" the timestamp ends in would mislead.
        Some(t) => format!(
            "{} {label}_{:012X}.{ext}",
            utc_timestamp(t.max(0) as u64).trim_end_matches(" UTC"),
            c.offset
        ),
        None => format!("{label}_{:012X}.{ext}", c.offset),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cannot_be_written_does_not_hold_up_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, b"x").unwrap();
        let (empty_tx, empty) = channel();
        for _ in 0..2 {
            empty_tx.send(Vec::new()).unwrap();
        }
        let (pieces, incoming) = channel();
        let failed = Arc::new(AtomicBool::new(false));
        let job = Incoming {
            index: 0,
            target: blocker.join("child.jpg"),
            modified: None,
            pieces: incoming,
            failed: failed.clone(),
        };
        let writer = std::thread::spawn(move || save_file(job, &empty_tx, &mut [0; 512]));
        let mut feeder = Feeder {
            buf: None,
            pipe: Pipe {
                empty: &empty,
                pieces,
                failed,
            },
            on_bytes: &mut |_| {},
        };
        // Far more than the buffers hold: this ends only if they come back.
        let mut data = io::repeat(7).take(64 * BUFFER as u64);
        assert!(io::copy(&mut data, &mut feeder).is_err());
        feeder.finish(Piece::Abandoned(Failure::File("reading stopped".into())));
        let Err(Failure::File(why)) = writer.join().unwrap() else {
            panic!("must fail");
        };
        assert!(why.starts_with("cannot write"), "{why}");
        assert_eq!(empty.iter().count(), 2);
        assert_eq!(fs::read(&blocker).unwrap(), b"x");
    }

    #[test]
    fn a_full_destination_is_told_apart_from_other_errors() {
        let full = io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 });
        let path = Path::new("a.jpg");
        assert!(matches!(
            dest_failure(&full, path),
            Failure::DestinationFull(_)
        ));
        let denied = io::ErrorKind::PermissionDenied.into();
        assert!(matches!(dest_failure(&denied, path), Failure::File(_)));
    }
}
