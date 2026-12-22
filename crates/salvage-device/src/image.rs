//! ddrescue-style imaging engine. This is the only module that writes to disk files
//! other than the map; it must never be handed anything but the image output path.

use crate::map::{load_regions, map_path_for, save_regions};
use crate::regions::{RegionMap, State};
use salvage_io::model::{ImagingOptions, ImagingPhase, ImagingProgress, ImagingReport};
use salvage_io::{is_device_lost, BlockSource, CancelToken, Result, SalvageError};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_CHUNK: u64 = 64 << 20;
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
        out,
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

    let run = engine.run();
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

struct Engine<'a> {
    src: &'a dyn BlockSource,
    out: ImageOut,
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
    fn run(&mut self) -> Result<()> {
        let total = self.regions.total();
        if total == 0 {
            return Ok(());
        }
        let mut buf = vec![0u8; self.chunk.min(total) as usize];
        self.copy_pass(&mut buf)?;
        self.scrape_pass(&mut buf)?;
        self.retry_pass(&mut buf)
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

    fn copy_pass(&mut self, buf: &mut [u8]) -> Result<()> {
        self.enter(ImagingPhase::Copying);
        let chunk = self.chunk;
        let max_skip = (self.regions.total() / 64 / chunk).max(1) * chunk;
        let mut cursor = 0u64;
        let mut consecutive_errors = 0u32;
        while let Some(r) = self.regions.next_in(cursor, &[State::Untried]) {
            let len = r.len.min(chunk - r.start % chunk);
            self.position = r.start;
            if self.attempt(buf, r.start, len)? {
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

    fn scrape_pass(&mut self, buf: &mut [u8]) -> Result<()> {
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
            self.scrape_range(buf, &ladder, r.start, r.end(), level)?;
            cursor = r.end();
        }
        Ok(())
    }

    fn scrape_range(
        &mut self,
        buf: &mut [u8],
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
            if !self.attempt(buf, pos, len)? {
                if level + 1 < ladder.len() {
                    self.scrape_range(buf, ladder, pos, piece_end, level + 1)?;
                } else {
                    self.regions.set(pos, len, State::Bad);
                }
            }
            pos = piece_end;
        }
        Ok(())
    }

    fn retry_pass(&mut self, buf: &mut [u8]) -> Result<()> {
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
                    self.attempt(buf, pos, piece_end - pos)?;
                    pos = piece_end;
                }
            }
        }
        Ok(())
    }

    /// Reads `[start, start+len)`; on success writes it to the image and marks it finished.
    /// Returns `Ok(false)` for a read error (the caller decides how to classify it).
    fn attempt(&mut self, buf: &mut [u8], start: u64, len: u64) -> Result<bool> {
        if self.cancel.is_cancelled() {
            return Err(SalvageError::Cancelled);
        }
        let data = &mut buf[..len as usize];
        let ok = match self.src.read_exact_at(start, data) {
            Ok(()) => {
                self.out
                    .write_all_at(data, start)
                    .map_err(|source| SalvageError::IoAt {
                        offset: start,
                        source,
                    })?;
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
        self.tick()?;
        Ok(ok)
    }

    fn tick(&mut self) -> Result<()> {
        let now = Instant::now();
        if now.duration_since(self.last_save) >= self.save_interval {
            self.save_map()?;
        }
        if now.duration_since(self.last_emit) >= PROGRESS_INTERVAL {
            self.emit(false);
        }
        Ok(())
    }

    /// The image is flushed first so the map never claims data the disk does not hold.
    fn save_map(&mut self) -> Result<()> {
        self.out
            .sync()
            .map_err(|e| SalvageError::Other(format!("cannot flush image to disk: {e}")))?;
        save_regions(self.map_path, self.source_label, &self.regions)?;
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
