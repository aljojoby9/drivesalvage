//! ddrescue-style imaging engine. This is the only module that writes to disk files
//! other than the map; it must never be handed anything but the image output path.

use crate::map::{load_regions, map_path_for, save_regions};
use crate::regions::{RegionMap, State};
use salvage_io::model::{ImagingOptions, ImagingPhase, ImagingProgress, ImagingReport};
use salvage_io::{is_device_lost, BlockSource, CancelToken, Result, SalvageError};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const MAX_CHUNK: u64 = 64 << 20;
/// Memory for data that is read but not yet written.
const IN_FLIGHT: u64 = 4 << 20;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Forced progress events closer together than this are too short to give a rate.
const MIN_RATE_WINDOW: Duration = Duration::from_millis(20);
const RATE_SMOOTHING: f64 = 0.3;

pub fn create_image(
    src: &dyn BlockSource,
    image_path: &Path,
    opts: &ImagingOptions,
    progress: &mut dyn FnMut(&ImagingProgress),
    cancel: &CancelToken,
) -> Result<ImagingReport> {
    let started = Instant::now();
    let source_label = src.describe();
    let map_path = map_path_for(image_path);
    refuse_unsafe_output(&source_label, image_path)?;
    if opts.chunk_size == 0 {
        return Err(SalvageError::Other(
            "imaging chunk_size must be greater than zero".into(),
        ));
    }

    let total = src.len();
    let sector = u64::from(src.sector_size()).max(1);
    let chunk = (u64::from(opts.chunk_size) / sector * sector).clamp(sector, MAX_CHUNK.max(sector));

    let (regions, out) = if map_path.exists() {
        resume_state(&map_path, image_path, total, &source_label)?
    } else {
        (RegionMap::new(total), ImageOut::create(image_path, total)?)
    };

    let mut engine = Engine {
        src,
        out: &out,
        regions,
        map_path: &map_path,
        source_label: &source_label,
        sector,
        chunk,
        retries: opts.retries,
        save_interval: Duration::from_secs(opts.map_save_interval_secs),
        last_save: Instant::now(),
        progress,
        cancel,
        phase: ImagingPhase::Copying,
        position: 0,
        last_emit: Instant::now(),
        rate: RateMeter::new(),
    };
    // Persist immediately so a crash right after start still leaves a resumable pair.
    engine.save_map()?;

    let run = engine.run_with_writer();
    let saved = engine.save_map();
    let completed = match run {
        Ok(()) => true,
        Err(SalvageError::Cancelled) => false,
        Err(e) => {
            if let Err(save_err) = saved {
                log::error!("could not save map after failure: {save_err}");
            }
            return Err(e);
        }
    };
    saved?;
    if completed {
        engine.phase = ImagingPhase::Finished;
    }
    engine.emit(true);

    Ok(ImagingReport {
        image_path: image_path.to_path_buf(),
        map_path: map_path.clone(),
        total,
        rescued: engine.regions.bytes_in(State::Finished),
        bad_ranges: engine.regions.bad_ranges(),
        complete: completed && engine.regions.bytes_unresolved() == 0,
        elapsed_secs: started.elapsed().as_secs_f64(),
    })
}

fn resume_state(
    map_path: &Path,
    image_path: &Path,
    total: u64,
    source_label: &str,
) -> Result<(RegionMap, ImageOut)> {
    let loaded = load_regions(map_path)?;
    if loaded.total != total {
        return Err(SalvageError::Other(format!(
            "cannot resume: {} was made from a source of {} bytes but this source is {total} bytes. \
             Choose a different image path or delete the old image and map.",
            map_path.display(),
            loaded.total
        )));
    }
    if loaded.source != source_label {
        log::warn!(
            "resuming image made from '{}' with source '{source_label}'; sizes match, continuing",
            loaded.source
        );
    }
    let out = ImageOut::open_existing(image_path, total)?;
    Ok((loaded.regions, out))
}

fn refuse_unsafe_output(source_label: &str, image_path: &Path) -> Result<()> {
    let out = image_path.to_string_lossy();
    let is_device_namespace = out.starts_with(r"\\.\") || out.starts_with("/dev/");
    let same_text = if cfg!(windows) {
        out.eq_ignore_ascii_case(source_label)
    } else {
        out == source_label
    };
    let same_file = match (
        Path::new(source_label).canonicalize(),
        image_path.canonicalize(),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if is_device_namespace || same_text || same_file {
        return Err(SalvageError::Unsafe(format!(
            "the image path {} is the source device or a raw device path; an image must be a regular file on another disk",
            image_path.display()
        )));
    }
    Ok(())
}

/// The image file: created at full size, written with positional writes only.
struct ImageOut {
    file: File,
}

impl ImageOut {
    fn create(path: &Path, total: u64) -> Result<Self> {
        let existing = std::fs::metadata(path).map(|m| m.len());
        if let Ok(len) = existing {
            if len > 0 {
                return Err(SalvageError::Other(format!(
                    "{} already exists but has no map file ({}); refusing to overwrite it. \
                     Choose another path or delete it.",
                    path.display(),
                    map_path_for(path).display()
                )));
            }
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| ctx(e, "create image", path))?;
        file.set_len(total)
            .map_err(|e| ctx(e, "allocate image of the full size", path))?;
        Ok(Self { file })
    }

    fn open_existing(path: &Path, total: u64) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| ctx(e, "open image to resume", path))?;
        let len = file
            .metadata()
            .map_err(|e| ctx(e, "stat image", path))?
            .len();
        if len != total {
            return Err(SalvageError::Other(format!(
                "cannot resume: image {} is {len} bytes but the map expects {total}",
                path.display()
            )));
        }
        Ok(Self { file })
    }

    fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            let n = write_at(&self.file, buf, offset)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "image write returned zero bytes",
                ));
            }
            buf = &buf[n..];
            offset += n as u64;
        }
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }
}

fn ctx(e: io::Error, what: &str, path: &Path) -> SalvageError {
    SalvageError::Other(format!("cannot {what} {}: {e}", path.display()))
}

#[cfg(unix)]
fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, buf, offset)
}

#[cfg(windows)]
fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, buf, offset)
}

struct RateMeter {
    since: Instant,
    bytes: u64,
    smoothed: f64,
    primed: bool,
}

impl RateMeter {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            bytes: 0,
            smoothed: 0.0,
            primed: false,
        }
    }

    fn sample(&mut self, now: Instant) -> f64 {
        let dt = now.duration_since(self.since);
        if dt >= MIN_RATE_WINDOW {
            let instant = self.bytes as f64 / dt.as_secs_f64();
            self.smoothed = if self.primed {
                RATE_SMOOTHING * instant + (1.0 - RATE_SMOOTHING) * self.smoothed
            } else {
                instant
            };
            self.primed = true;
            self.since = now;
            self.bytes = 0;
        }
        self.smoothed
    }
}

enum Order {
    Write {
        data: Vec<u8>,
        start: u64,
        len: u64,
    },
    /// Everything ordered before this is what these regions describe.
    SaveMap(RegionMap),
}

/// The reading side of the writer thread, so that the drive never waits for the image.
struct Pipe<'a> {
    buf: Vec<u8>,
    orders: Sender<Order>,
    /// Buffers the writer is done with.
    empty: Receiver<Vec<u8>>,
    status: &'a WriterStatus,
}

#[derive(Default)]
struct WriterStatus {
    failed: AtomicBool,
    saving: AtomicBool,
}

impl Pipe<'_> {
    /// Hands over the first `len` bytes of `buf`, waiting if the writer is far behind.
    fn write(&mut self, start: u64, len: u64) -> Result<()> {
        let next = self.empty.recv().map_err(|_| writer_stopped())?;
        let data = std::mem::replace(&mut self.buf, next);
        self.order(Order::Write { data, start, len })
    }

    fn order(&self, order: Order) -> Result<()> {
        self.orders.send(order).map_err(|_| writer_stopped())
    }
}

/// Only seen when the writer panicked; otherwise its own error is reported instead.
fn writer_stopped() -> SalvageError {
    SalvageError::Other("writing the image stopped unexpectedly".into())
}

#[derive(Default)]
struct WriterResult {
    error: Option<SalvageError>,
    /// `(start, len)` of data that never reached the image.
    unwritten: Vec<(u64, u64)>,
}

fn write_orders(
    out: &ImageOut,
    map_path: &Path,
    source_label: &str,
    orders: &Receiver<Order>,
    empty: &Sender<Vec<u8>>,
    status: &WriterStatus,
) -> WriterResult {
    let mut result = WriterResult::default();
    for order in orders {
        let done = match &order {
            _ if result.error.is_some() => Ok(()),
            Order::Write { data, start, len } => out
                .write_all_at(&data[..*len as usize], *start)
                .map_err(|source| SalvageError::IoAt {
                    offset: *start,
                    source,
                }),
            Order::SaveMap(regions) => save_synced(out, map_path, source_label, regions),
        };
        if let Err(e) = done {
            result.error = Some(e);
            status.failed.store(true, Ordering::Relaxed);
        }
        match order {
            Order::Write { data, start, len } => {
                if result.error.is_some() {
                    result.unwritten.push((start, len));
                }
                // Fails only when reading is over and no more buffers are needed.
                let _ = empty.send(data);
            }
            Order::SaveMap(_) => status.saving.store(false, Ordering::Relaxed),
        }
    }
    result
}

/// The image is flushed first so the map never claims data the disk does not hold.
fn save_synced(
    out: &ImageOut,
    map_path: &Path,
    source_label: &str,
    regions: &RegionMap,
) -> Result<()> {
    out.sync()
        .map_err(|e| SalvageError::Other(format!("cannot flush image to disk: {e}")))?;
    save_regions(map_path, source_label, regions)
}

struct Engine<'a> {
    src: &'a dyn BlockSource,
    out: &'a ImageOut,
    regions: RegionMap,
    map_path: &'a Path,
    source_label: &'a str,
    sector: u64,
    chunk: u64,
    retries: u32,
    save_interval: Duration,
    last_save: Instant,
    progress: &'a mut dyn FnMut(&ImagingProgress),
    cancel: &'a CancelToken,
    phase: ImagingPhase,
    position: u64,
    last_emit: Instant,
    rate: RateMeter,
}

impl Engine<'_> {
    fn run_with_writer(&mut self) -> Result<()> {
        let total = self.regions.total();
        if total == 0 {
            return Ok(());
        }
        let size = self.chunk.min(total);
        let status = WriterStatus::default();
        let (out, map_path, source_label) = (self.out, self.map_path, self.source_label);
        let (run, written) = std::thread::scope(|scope| {
            let (orders, incoming) = channel();
            let (returned, empty) = channel();
            for _ in 0..(IN_FLIGHT / size).clamp(1, 4) {
                // The receiver is in this function, so this cannot fail.
                let _ = returned.send(vec![0u8; size as usize]);
            }
            let status = &status;
            let writer = scope.spawn(move || {
                write_orders(out, map_path, source_label, &incoming, &returned, status)
            });
            let mut pipe = Pipe {
                buf: vec![0u8; size as usize],
                orders,
                empty,
                status,
            };
            let run = self.run(&mut pipe);
            drop(pipe);
            let written = writer.join().unwrap_or_else(|_| WriterResult {
                error: Some(writer_stopped()),
                unwritten: vec![(0, total)],
            });
            (run, written)
        });
        // These were counted as copied when they were handed over.
        for (start, len) in written.unwritten {
            self.regions.set(start, len, State::Untried);
        }
        written.error.map_or(run, Err)
    }

    fn run(&mut self, pipe: &mut Pipe) -> Result<()> {
        self.copy_pass(pipe)?;
        self.scrape_pass(pipe)?;
        self.retry_pass(pipe)
    }

    fn enter(&mut self, phase: ImagingPhase) {
        self.phase = phase;
        self.emit(true);
    }

    /// Sizes tried when re-reading a failed area: whole chunk, then 1/16th, then one sector.
    fn ladder(&self) -> Vec<u64> {
        let mut sizes = vec![self.chunk];
        let mid = self.chunk / 16 / self.sector * self.sector;
        if mid > self.sector {
            sizes.push(mid);
        }
        if self.sector < *sizes.last().unwrap_or(&self.sector) {
            sizes.push(self.sector);
        }
        sizes
    }

    fn copy_pass(&mut self, pipe: &mut Pipe) -> Result<()> {
        self.enter(ImagingPhase::Copying);
        let chunk = self.chunk;
        let max_skip = (self.regions.total() / 64 / chunk).max(1) * chunk;
        let mut cursor = 0u64;
        let mut consecutive_errors = 0u32;
        while let Some(r) = self.regions.next_in(cursor, &[State::Untried]) {
            let len = r.len.min(chunk - r.start % chunk);
            self.position = r.start;
            if self.attempt(pipe, r.start, len)? {
                consecutive_errors = 0;
                cursor = r.start + len;
            } else {
                self.regions.set(r.start, len, State::Failed);
                consecutive_errors += 1;
                let skip = chunk
                    .checked_shl((consecutive_errors - 1).min(30))
                    .unwrap_or(max_skip)
                    .min(max_skip);
                cursor = r.start + len + skip;
            }
        }
        Ok(())
    }

    fn scrape_pass(&mut self, pipe: &mut Pipe) -> Result<()> {
        self.enter(ImagingPhase::Scraping);
        let ladder = self.ladder();
        let mut cursor = 0u64;
        while let Some(r) = self
            .regions
            .next_in(cursor, &[State::Untried, State::Failed])
        {
            // A failed chunk is already known not to read whole.
            let level = if r.state == State::Failed {
                1.min(ladder.len() - 1)
            } else {
                0
            };
            self.scrape_range(pipe, &ladder, r.start, r.end(), level)?;
            cursor = r.end();
        }
        Ok(())
    }

    fn scrape_range(
        &mut self,
        pipe: &mut Pipe,
        ladder: &[u64],
        start: u64,
        end: u64,
        level: usize,
    ) -> Result<()> {
        let size = ladder[level];
        let mut pos = start;
        while pos < end {
            let piece_end = ((pos / size + 1) * size).min(end);
            let len = piece_end - pos;
            self.position = pos;
            if !self.attempt(pipe, pos, len)? {
                if level + 1 < ladder.len() {
                    self.scrape_range(pipe, ladder, pos, piece_end, level + 1)?;
                } else {
                    self.regions.set(pos, len, State::Bad);
                }
            }
            pos = piece_end;
        }
        Ok(())
    }

    fn retry_pass(&mut self, pipe: &mut Pipe) -> Result<()> {
        self.enter(ImagingPhase::Retrying);
        for _ in 0..self.retries {
            let bad = self.regions.bad_ranges();
            if bad.is_empty() {
                break;
            }
            for range in bad {
                let mut pos = range.start;
                while pos < range.end() {
                    let piece_end = ((pos / self.sector + 1) * self.sector).min(range.end());
                    self.position = pos;
                    self.attempt(pipe, pos, piece_end - pos)?;
                    pos = piece_end;
                }
            }
        }
        Ok(())
    }

    /// Reads `[start, start+len)`; on success hands it to the writer and marks it finished.
    /// Returns `Ok(false)` for a read error (the caller decides how to classify it).
    fn attempt(&mut self, pipe: &mut Pipe, start: u64, len: u64) -> Result<bool> {
        if self.cancel.is_cancelled() {
            return Err(SalvageError::Cancelled);
        }
        if pipe.status.failed.load(Ordering::Relaxed) {
            return Err(writer_stopped());
        }
        let ok = match self.src.read_exact_at(start, &mut pipe.buf[..len as usize]) {
            Ok(()) => {
                pipe.write(start, len)?;
                self.regions.set(start, len, State::Finished);
                self.rate.bytes += len;
                true
            }
            // Marking the rest of a missing drive "bad" would make this image look finished
            // and unlock erasing the drive. Stop instead; the image can be resumed.
            Err(e) if is_device_lost(&e) => {
                log::error!("lost {}: {e}", self.source_label);
                return Err(SalvageError::Disconnected);
            }
            Err(e) => {
                log::debug!("read failed at {start}+{len} on {}: {e}", self.source_label);
                false
            }
        };
        self.tick(pipe)?;
        Ok(ok)
    }

    fn tick(&mut self, pipe: &Pipe) -> Result<()> {
        let now = Instant::now();
        // Flushing a slow disk can take longer than the interval; one save at a time is enough.
        if now.duration_since(self.last_save) >= self.save_interval
            && !pipe.status.saving.swap(true, Ordering::Relaxed)
        {
            pipe.order(Order::SaveMap(self.regions.clone()))?;
            self.last_save = now;
        }
        if now.duration_since(self.last_emit) >= PROGRESS_INTERVAL {
            self.emit(false);
        }
        Ok(())
    }

    /// Only while no writer is running, which would still have data to write.
    fn save_map(&mut self) -> Result<()> {
        save_synced(self.out, self.map_path, self.source_label, &self.regions)?;
        self.last_save = Instant::now();
        Ok(())
    }

    fn emit(&mut self, force: bool) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_emit) < PROGRESS_INTERVAL {
            return;
        }
        self.last_emit = now;
        let snapshot = ImagingProgress {
            phase: self.phase,
            total: self.regions.total(),
            rescued: self.regions.bytes_in(State::Finished),
            bad: self.regions.bytes_in(State::Bad),
            pending: self.regions.bytes_unresolved(),
            position: self.position,
            bytes_per_sec: self.rate.sample(now),
        };
        (self.progress)(&snapshot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salvage_io::ByteRange;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const SECTOR: u64 = 512;

    struct SimSource {
        data: Vec<u8>,
        bad_sectors: HashSet<u64>,
        /// Sectors in these ranges read fine alone but any multi-sector read fails.
        chunk_hostile: Vec<std::ops::Range<u64>>,
        /// Sector -> number of initial touches that fail before it reads fine.
        flaky: Mutex<HashMap<u64, u32>>,
        reads: AtomicU64,
        cancel_after: Option<(u64, CancelToken)>,
        unplug_after: Option<u64>,
    }

    impl SimSource {
        fn new(len: usize) -> Self {
            let data = (0..len).map(|i| ((i * 31 + 7) % 255 + 1) as u8).collect();
            Self {
                data,
                bad_sectors: HashSet::new(),
                chunk_hostile: Vec::new(),
                flaky: Mutex::new(HashMap::new()),
                reads: AtomicU64::new(0),
                cancel_after: None,
                unplug_after: None,
            }
        }
    }

    impl BlockSource for SimSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some((limit, token)) = &self.cancel_after {
                if n >= *limit {
                    token.cancel();
                }
            }
            if self.unplug_after.is_some_and(|limit| n > limit) {
                return Err(io::ErrorKind::NotConnected.into());
            }
            if offset >= self.len() {
                return Ok(0);
            }
            let n = buf.len().min((self.len() - offset) as usize);
            let first = offset / SECTOR;
            let last = (offset + n as u64 - 1) / SECTOR;
            for s in first..=last {
                if self.bad_sectors.contains(&s) {
                    return Err(io::Error::other("bad sector"));
                }
                if last > first && self.chunk_hostile.iter().any(|r| r.contains(&s)) {
                    return Err(io::Error::other("chunk read failed"));
                }
                let mut flaky = self.flaky.lock().unwrap();
                if let Some(left) = flaky.get_mut(&s) {
                    if *left > 0 {
                        *left -= 1;
                        return Err(io::Error::other("flaky"));
                    }
                }
            }
            buf[..n].copy_from_slice(&self.data[offset as usize..offset as usize + n]);
            Ok(n)
        }

        fn describe(&self) -> String {
            "sim-device".into()
        }
    }

    fn opts(chunk: u32) -> ImagingOptions {
        ImagingOptions {
            chunk_size: chunk,
            retries: 1,
            map_save_interval_secs: 0,
        }
    }

    fn damaged_source() -> SimSource {
        let mut s = SimSource::new(600 * 512 + 123);
        s.bad_sectors = [3, 77, 78, 120, 300, 600].into_iter().collect();
        s.chunk_hostile = std::iter::once(100..140).collect();
        s.flaky = Mutex::new(HashMap::from([(200, 2)]));
        s
    }

    fn expected_image(s: &SimSource) -> Vec<u8> {
        let mut want = s.data.clone();
        for &b in &s.bad_sectors {
            let start = (b * SECTOR) as usize;
            let end = (start + SECTOR as usize).min(want.len());
            want[start..end].fill(0);
        }
        want
    }

    fn expected_bad() -> Vec<ByteRange> {
        let r = |start, len| ByteRange { start, len };
        vec![
            r(3 * 512, 512),
            r(77 * 512, 1024),
            r(120 * 512, 512),
            r(300 * 512, 512),
            r(600 * 512, 123),
        ]
    }

    #[test]
    fn images_around_bad_sectors_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.img");
        let src = damaged_source();
        let mut phases = Vec::new();
        let report = create_image(
            &src,
            &path,
            &opts(8192),
            &mut |p| phases.push(p.phase),
            &CancelToken::new(),
        )
        .unwrap();

        assert!(report.complete);
        assert_eq!(report.total, src.len());
        assert_eq!(report.bad_ranges, expected_bad());
        assert_eq!(report.rescued, src.len() - (5 * 512 + 123));
        assert_eq!(std::fs::read(&path).unwrap(), expected_image(&src));

        let map = crate::load_map(&report.map_path).unwrap();
        assert_eq!(map.bad_ranges, expected_bad());
        assert!(map.complete);
        assert_eq!(map.total, src.len());

        assert_eq!(phases.last(), Some(&ImagingPhase::Finished));
        let order: Vec<_> = phases.iter().copied().fold(Vec::new(), |mut v, p| {
            if v.last() != Some(&p) {
                v.push(p);
            }
            v
        });
        assert_eq!(
            order,
            vec![
                ImagingPhase::Copying,
                ImagingPhase::Scraping,
                ImagingPhase::Retrying,
                ImagingPhase::Finished
            ]
        );
    }

    #[test]
    fn unplugging_stops_the_copy_and_it_can_be_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.img");
        let mut src = SimSource::new(200 * 512);
        src.unplug_after = Some(3);
        let run = |src: &SimSource| {
            create_image(src, &path, &opts(8192), &mut |_| {}, &CancelToken::new())
        };
        assert!(matches!(run(&src), Err(SalvageError::Disconnected)));
        let map = crate::load_map(&crate::map_path_for(&path)).unwrap();
        assert!(!map.complete, "a missing drive must not look fully copied");
        assert!(map.bad_ranges.is_empty());

        src.unplug_after = None;
        let report = run(&src).unwrap();
        assert!(report.complete && report.bad_ranges.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), src.data);
    }

    #[test]
    fn data_that_could_not_be_written_is_not_counted_as_copied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.img");
        let src = SimSource::new(64 * 8192);
        std::fs::write(&path, vec![0u8; src.data.len()]).unwrap();
        // Writing through a read-only handle fails, as it does on a full disk.
        let out = ImageOut {
            file: File::open(&path).unwrap(),
        };
        let map_path = map_path_for(&path);
        let cancel = CancelToken::new();
        let mut engine = Engine {
            src: &src,
            out: &out,
            regions: RegionMap::new(src.len()),
            map_path: &map_path,
            source_label: "sim-device",
            sector: SECTOR,
            chunk: 8192,
            retries: 1,
            save_interval: Duration::from_secs(3600),
            last_save: Instant::now(),
            progress: &mut |_| {},
            cancel: &cancel,
            phase: ImagingPhase::Copying,
            position: 0,
            last_emit: Instant::now(),
            rate: RateMeter::new(),
        };
        assert!(matches!(
            engine.run_with_writer(),
            Err(SalvageError::IoAt { offset: 0, .. })
        ));
        assert_eq!(engine.regions.bytes_in(State::Finished), 0);
        assert_eq!(engine.regions.bytes_unresolved(), src.len());
    }

    #[test]
    fn a_map_that_cannot_be_saved_stops_the_copy_and_it_can_be_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.img");
        let map_path = map_path_for(&path);
        let src = SimSource::new(200 * 8192);
        let in_the_way = dir.path().join("d.img.map.tmp");
        let run = |progress: &mut dyn FnMut(&ImagingProgress)| {
            create_image(&src, &path, &opts(8192), progress, &CancelToken::new())
        };
        let err = run(&mut |_| {
            let _ = std::fs::create_dir(&in_the_way);
        })
        .unwrap_err();
        assert!(err.to_string().contains("cannot save map file"), "{err}");
        assert!(!crate::load_map(&map_path).unwrap().complete);

        std::fs::remove_dir(&in_the_way).unwrap();
        assert!(run(&mut |_| {}).unwrap().complete);
        assert_eq!(std::fs::read(&path).unwrap(), src.data);
    }

    #[test]
    fn resume_after_cancel_matches_uninterrupted_run() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.img");
        let baseline = create_image(
            &damaged_source(),
            &fresh,
            &opts(8192),
            &mut |_| {},
            &CancelToken::new(),
        )
        .unwrap();

        let resumed = dir.path().join("resumed.img");
        for stop_after in [5u64, 40, 120] {
            let _ = std::fs::remove_file(&resumed);
            let _ = std::fs::remove_file(map_path_for(&resumed));
            let token = CancelToken::new();
            let mut first = damaged_source();
            first.cancel_after = Some((stop_after, token.clone()));
            let partial = create_image(&first, &resumed, &opts(8192), &mut |_| {}, &token).unwrap();
            assert!(!partial.complete, "stop_after {stop_after}");
            assert!(map_path_for(&resumed).exists());

            let done = create_image(
                &damaged_source(),
                &resumed,
                &opts(8192),
                &mut |_| {},
                &CancelToken::new(),
            )
            .unwrap();
            assert!(done.complete);
            assert_eq!(
                done.bad_ranges, baseline.bad_ranges,
                "stop_after {stop_after}"
            );
            assert_eq!(
                std::fs::read(&resumed).unwrap(),
                std::fs::read(&fresh).unwrap()
            );
        }
    }

    #[test]
    fn fast_pass_skips_over_dead_areas() {
        let mut src = SimSource::new(2048 * 512);
        src.bad_sectors = (200..1500).collect();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dead.img");
        let report =
            create_image(&src, &path, &opts(4096), &mut |_| {}, &CancelToken::new()).unwrap();
        assert_eq!(
            report.bad_ranges,
            vec![ByteRange {
                start: 200 * 512,
                len: 1300 * 512
            }]
        );
        assert!(report.complete);
    }

    #[test]
    fn empty_and_tiny_sources() {
        let dir = tempfile::tempdir().unwrap();
        for len in [0usize, 1, 511, 513] {
            let src = SimSource::new(len);
            let path = dir.path().join(format!("t{len}.img"));
            let report =
                create_image(&src, &path, &opts(4096), &mut |_| {}, &CancelToken::new()).unwrap();
            assert!(report.complete, "len {len}");
            assert!(report.bad_ranges.is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), src.data);
        }
    }

    #[test]
    fn resume_rejects_mismatched_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.img");
        create_image(
            &SimSource::new(8192),
            &path,
            &opts(4096),
            &mut |_| {},
            &CancelToken::new(),
        )
        .unwrap();
        let err = create_image(
            &SimSource::new(4096),
            &path,
            &opts(4096),
            &mut |_| {},
            &CancelToken::new(),
        )
        .unwrap_err();
        assert!(matches!(err, SalvageError::Other(m) if m.contains("cannot resume")));
    }

    #[test]
    fn refuses_unsafe_outputs_and_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let src = SimSource::new(4096);
        let token = CancelToken::new();
        let err = create_image(
            &src,
            Path::new("sim-device"),
            &opts(4096),
            &mut |_| {},
            &token,
        )
        .unwrap_err();
        assert!(matches!(err, SalvageError::Unsafe(_)));
        let err = create_image(
            &src,
            Path::new(r"\\.\PhysicalDrive1"),
            &opts(4096),
            &mut |_| {},
            &token,
        )
        .unwrap_err();
        assert!(matches!(err, SalvageError::Unsafe(_)));

        let existing = dir.path().join("precious.bin");
        std::fs::write(&existing, b"important").unwrap();
        let err = create_image(&src, &existing, &opts(4096), &mut |_| {}, &token).unwrap_err();
        assert!(matches!(err, SalvageError::Other(_)));
        assert_eq!(std::fs::read(&existing).unwrap(), b"important");

        let zero = ImagingOptions {
            chunk_size: 0,
            ..opts(4096)
        };
        assert!(create_image(&src, &dir.path().join("z.img"), &zero, &mut |_| {}, &token).is_err());
    }

    #[test]
    fn progress_is_throttled_and_consistent() {
        let src = SimSource::new(4 << 20);
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let started = Instant::now();
        create_image(
            &src,
            &dir.path().join("p.img"),
            &opts(4096),
            &mut |p| sink.lock().unwrap().push(p.clone()),
            &CancelToken::new(),
        )
        .unwrap();
        // The throttle is time-based, so the bound scales with how long a slow machine took.
        // The slack covers the forced events at start, phase changes and the end.
        let allowed = (started.elapsed().as_millis() / PROGRESS_INTERVAL.as_millis()) as usize + 10;
        let seen = seen.lock().unwrap();
        assert!(
            seen.len() <= allowed,
            "too many progress events: {} (allowed {allowed})",
            seen.len()
        );
        let last = seen.last().unwrap();
        assert_eq!((last.rescued, last.bad, last.pending), (4 << 20, 0, 0));
        assert!(seen
            .iter()
            .all(|p| p.rescued + p.bad + p.pending == p.total));
    }
}
