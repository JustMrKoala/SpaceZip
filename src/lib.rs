//! SpaceZip: a zip extractor that can free the already processed part of the
//! archive from disk while it extracts (hole punching on NTFS), so peak disk
//! usage is roughly max(archive, output) instead of archive + output.
//!
//! How `--consume` works:
//! 1. All entries are read from the central directory and sorted by the offset
//!    of their local header, so they are processed in on-disk order.
//! 2. A preflight check decides per entry whether it can be extracted. In
//!    consume mode any entry that would be skipped makes the whole run refuse
//!    to start, because its bytes would otherwise be freed without a copy.
//! 3. Each entry is extracted (the zip crate verifies the CRC at the end of
//!    the stream) and flushed to disk. Only then is the byte range from the
//!    frontier up to the end of that entry's compressed data deallocated with
//!    `FSCTL_SET_ZERO_DATA`. The logical size of the archive stays the same,
//!    so all offsets in the central directory remain valid.
//! 4. After the last entry the remainder (data descriptors, central
//!    directory) is freed as well and the empty archive is deleted.
//!
//! The end of an entry's compressed data is computed from the *local* header
//! (whose name and extra field lengths may differ from the central directory)
//! plus the compressed size from the central directory. That size is correct
//! for zip64 entries and for entries that use a data descriptor (whose local
//! header stores zero sizes). The data descriptor itself sits after the data
//! and is freed together with the next entry.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub mod context_menu;

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

/// Read buffer for the archive (the default 8 KiB means many small reads).
const READ_BUF: usize = 1 << 20;

/// Settings for one extraction run.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Free the archive while extracting and delete it at the end.
    pub consume: bool,
    /// Overwrite files that already exist in the destination.
    pub overwrite: bool,
}

/// An entry that was not extracted, with the reason why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub name: String,
    pub reason: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.reason)
    }
}

/// Progress information, passed to the callback after every entry.
#[derive(Debug, Clone)]
pub struct Progress<'a> {
    /// 1-based position of the entry that was just handled.
    pub done: usize,
    pub total: usize,
    pub name: &'a str,
    /// Uncompressed bytes written so far.
    pub written: u64,
    /// Sum of the uncompressed sizes of all entries.
    pub total_bytes: u64,
    /// Bytes of the archive that are still allocated on disk.
    pub archive_allocated: u64,
}

/// Result of a run that finished.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub entries: usize,
    pub files: usize,
    pub dirs: usize,
    /// Logical size of the archive.
    pub archive_len: u64,
    /// Uncompressed bytes written to the destination.
    pub written: u64,
    /// Highest measured value of (allocated archive bytes + written bytes).
    /// Measured after each entry is written and before its range is freed,
    /// which is where the real peak occurs.
    pub peak: u64,
    /// Entries that were skipped or failed.
    pub problems: Vec<Problem>,
    /// Allocated size of the archive after the last punch, just before it
    /// was deleted (only in consume mode).
    pub final_allocated: Option<u64>,
    pub archive_deleted: bool,
}

impl Report {
    /// Peak usage without hole punching: the whole archive plus all output.
    pub fn naive_peak(&self) -> u64 {
        self.archive_len + self.written
    }
}

/// Reasons a run did not finish.
#[derive(Debug)]
pub enum Error {
    /// Nothing was changed: the archive could not be read, the destination
    /// could not be created, or the file system does not support sparse files.
    Fatal(BoxErr),
    /// Consume mode refused to start because some entries would be lost.
    /// The archive is untouched.
    Refused(Vec<Problem>),
    /// Consume mode stopped midway. Bytes `0..freed_up_to` of the archive are
    /// already deallocated; entries starting at or after that offset and the
    /// central directory are intact.
    ConsumeAborted {
        entry: String,
        freed_up_to: u64,
        cause: BoxErr,
        report: Report,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Fatal(e) => write!(f, "{e}"),
            Error::Refused(problems) => {
                writeln!(
                    f,
                    "--consume geweigerd: {} entr{} kunnen niet worden uitgepakt en zouden verloren gaan.",
                    problems.len(),
                    if problems.len() == 1 { "y" } else { "ies" }
                )?;
                for p in problems {
                    writeln!(f, "  {p}")?;
                }
                write!(f, "Het archief is niet gewijzigd. Pak uit zonder --consume, of los de oorzaak op (bijvoorbeeld met --overwrite).")
            }
            Error::ConsumeAborted {
                entry,
                freed_up_to,
                cause,
                report,
            } => {
                writeln!(f, "uitpakken gestopt bij '{entry}': {cause}")?;
                writeln!(
                    f,
                    "LET OP: het archief is al deels vrijgegeven (bytes 0 tot {freed_up_to} zijn gewist)."
                )?;
                writeln!(
                    f,
                    "{} bestand(en) waren al uitgepakt. De resterende entries en de central directory zijn nog intact.",
                    report.files
                )?;
                write!(
                    f,
                    "Het archief is niet verwijderd. Draai opnieuw zonder --consume om de resterende entries te redden."
                )
            }
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
}

/// Metadata per zip entry, collected up front from the central directory.
struct Entry {
    index: usize,
    header_start: u64,
    compressed_size: u64,
    size: u64,
    kind: Kind,
    name: String,
    out_path: Option<PathBuf>,
    /// Why this entry will not be extracted, decided in the preflight.
    skip: Option<String>,
}

/// Extracts `archive_path` into `dest`.
///
/// `progress` is called after every entry. In normal mode problems with single
/// entries are collected in [`Report::problems`] and extraction continues.
pub fn extract(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    mut progress: impl FnMut(&Progress),
) -> Result<Report, Error> {
    let fatal = |e: BoxErr| Error::Fatal(e);

    let archive_len = fs::metadata(archive_path)
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?
        .len();
    let file = File::open(archive_path)
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let mut archive = zip::ZipArchive::new(BufReader::with_capacity(READ_BUF, file))
        .map_err(|e| Error::Fatal(format!("geen geldig zip-archief: {e}").into()))?;

    let mut entries = read_entries(&archive, dest).map_err(fatal)?;
    // Process in on-disk order so that everything before the current entry is already consumed.
    entries.sort_by_key(|e| e.header_start);

    // Second handle for reading local headers, so the zip reader's position is not disturbed.
    let mut header_reader = File::open(archive_path).map_err(|e| fatal(e.into()))?;
    // An unreadable local header is only fatal for consume mode (which needs the
    // exact end of every entry). In normal mode the entry itself will fail and be
    // reported, which also lets you rescue the rest of a half consumed archive.
    let ends: Vec<Result<u64, String>> = entries
        .iter()
        .map(|e| {
            data_end(&mut header_reader, e.header_start, e.compressed_size)
                .map_err(|err| format!("lokale header is onleesbaar: {err}"))
        })
        .collect();

    preflight(&mut entries, opts.overwrite);

    // The zip crate keeps only the last of several entries with exactly the same
    // name. Count the records in the central directory to notice hidden ones.
    let hidden = central_directory_count(&mut header_reader, archive_len)
        .ok()
        .flatten()
        .map(|n| n.saturating_sub(entries.len() as u64))
        .unwrap_or(0);
    let hidden_problem = (hidden > 0).then(|| Problem {
        name: "(archief)".into(),
        reason: format!(
            "{hidden} entr{} met exact dezelfde naam als een latere entry, alleen de laatste versie wordt uitgepakt",
            if hidden == 1 { "y" } else { "ies" }
        ),
    });

    if opts.consume {
        let mut refused: Vec<Problem> = entries
            .iter()
            .filter_map(|e| {
                e.skip.as_ref().map(|r| Problem {
                    name: e.name.clone(),
                    reason: r.clone(),
                })
            })
            .collect();
        if let (Some(p), false) = (&hidden_problem, opts.overwrite) {
            let mut p = p.clone();
            p.reason.push_str(" (gebruik --overwrite als dat de bedoeling is)");
            refused.push(p);
        }
        for (e, end) in entries.iter().zip(&ends) {
            if let Err(reason) = end {
                refused.push(Problem {
                    name: e.name.clone(),
                    reason: reason.clone(),
                });
            }
        }
        // Ranges must not overlap, otherwise freeing one entry would destroy the next.
        for i in 1..entries.len() {
            if let Ok(prev_end) = ends[i - 1] {
                if entries[i].header_start < prev_end {
                    refused.push(Problem {
                        name: entries[i].name.clone(),
                        reason: "overlapt met de vorige entry in het archief".into(),
                    });
                }
            }
        }
        if let Some(Ok(last_end)) = ends.last() {
            if *last_end > archive_len {
                refused.push(Problem {
                    name: entries.last().map(|e| e.name.clone()).unwrap_or_default(),
                    reason: "gecomprimeerde data loopt voorbij het einde van het archief".into(),
                });
            }
        }
        if !refused.is_empty() {
            return Err(Error::Refused(refused));
        }
    }

    // Checked before the destination is created, so a refusal changes nothing.
    let punch_handle = if opts.consume {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(archive_path)
            .map_err(|e| Error::Fatal(format!("kan archief niet schrijfbaar openen: {e}").into()))?;
        set_sparse(&f).map_err(|e| {
            Error::Fatal(
                format!(
                    "dit bestandssysteem ondersteunt geen hole punching (nodig: NTFS op Windows, of ext4, xfs, btrfs of tmpfs op Linux): {e}"
                )
                .into(),
            )
        })?;
        Some(f)
    } else {
        None
    };

    fs::create_dir_all(dest)
        .map_err(|e| Error::Fatal(format!("kan doelmap niet maken: {e}").into()))?;

    let total_bytes: u64 = entries.iter().map(|e| e.size).sum();
    let mut report = Report {
        entries: entries.len(),
        archive_len,
        ..Default::default()
    };
    if !opts.consume {
        report.problems.extend(hidden_problem);
    }
    // In normal mode the archive is untouched: count its logical size (Linux
    // would otherwise round up to whole blocks and make the peak exceed A+B).
    let mut allocated = if opts.consume {
        allocated_size(archive_path).unwrap_or(archive_len)
    } else {
        archive_len
    };
    report.peak = allocated;
    let mut freer = punch_handle.map(|f| Freer::new(f, archive_len, entries.len()));

    for (i, e) in entries.iter().enumerate() {
        let outcome: Result<Option<File>, BoxErr> = match (&e.skip, &e.out_path) {
            (Some(reason), _) => {
                report.problems.push(Problem {
                    name: e.name.clone(),
                    reason: reason.clone(),
                });
                Ok(None)
            }
            (None, None) => unreachable!("preflight marks entries without a safe path"),
            (None, Some(out_path)) => match e.kind {
                Kind::Dir => fs::create_dir_all(out_path)
                    .map(|_| {
                        report.dirs += 1;
                        None
                    })
                    .map_err(Into::into),
                Kind::File => {
                    extract_file(&mut archive, e.index, out_path, opts, &mut report.written).map(
                        |f| {
                            report.files += 1;
                            Some(f)
                        },
                    )
                }
            },
        };

        let out_file = match outcome {
            Ok(f) => f,
            Err(cause) => {
                if let Some(fr) = freer.take() {
                    return Err(fr.abort(e.name.clone(), cause, report));
                }
                report.problems.push(Problem {
                    name: e.name.clone(),
                    reason: cause.to_string(),
                });
                None
            }
        };

        if let Some(fr) = freer.as_mut() {
            let end = *ends[i].as_ref().expect("checked in the consume preflight");
            fr.push(e.name.clone(), end, out_file);
            // Highest point for this entry: its output is written, its input not yet freed.
            allocated = allocated_size(archive_path).unwrap_or(allocated);
            report.peak = report.peak.max(allocated + report.written);
            if let Err((name, cause)) = fr.advance(false) {
                return Err(freer.take().unwrap().abort(name, cause, report));
            }
            allocated = allocated_size(archive_path).unwrap_or(allocated);
        } else {
            drop(out_file);
            report.peak = report.peak.max(allocated + report.written);
        }

        progress(&Progress {
            done: i + 1,
            total: entries.len(),
            name: &e.name,
            written: report.written,
            total_bytes,
            archive_allocated: allocated,
        });
    }

    if let Some(mut fr) = freer {
        if let Err((name, cause)) = fr.advance(true) {
            return Err(fr.abort(name, cause, report));
        }
        if let Err(cause) = fr.punch_to(archive_len) {
            return Err(fr.abort("(central directory)".into(), cause, report));
        }
        report.final_allocated = allocated_size(archive_path).ok();
        fr.finish();
        drop(archive);
        drop(header_reader);
        // Problems cannot occur here (consume mode aborts on them), but stay safe.
        if report.problems.is_empty() {
            fs::remove_file(archive_path).map_err(|e| Error::ConsumeAborted {
                entry: "(verwijderen)".into(),
                freed_up_to: archive_len,
                cause: format!("alles is uitgepakt, maar het lege archief kon niet worden verwijderd: {e}").into(),
                report: report.clone(),
            })?;
            report.archive_deleted = true;
        }
    }

    Ok(report)
}

/// Frees the archive in on-disk order, but only up to the first entry whose
/// output is not yet durable on disk.
///
/// `sync_all` on every output file is what makes consume mode safe, but doing it
/// inline made the run 60% slower (the disk write could no longer overlap with
/// decompression). So finished files go to a worker thread that syncs them, and
/// the archive range of an entry is freed once it and all entries before it are
/// synced. The amount of archive waiting for syncs is bounded, which bounds the
/// extra peak usage.
struct Freer {
    file: File,
    frontier: u64,
    /// Per entry, in on-disk order.
    ends: Vec<u64>,
    sizes: Vec<u64>,
    names: Vec<String>,
    durable: Vec<bool>,
    /// First entry whose range is not yet freed.
    head: usize,
    in_flight: usize,
    in_flight_bytes: u64,
    max_bytes: u64,
    tx: Option<std::sync::mpsc::Sender<(usize, File)>>,
    rx: std::sync::mpsc::Receiver<(usize, io::Result<()>)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Freer {
    const MAX_FILES: usize = 64;

    fn new(file: File, archive_len: u64, n: usize) -> Freer {
        let (tx, worker_rx) = std::sync::mpsc::channel::<(usize, File)>();
        let (worker_tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for (i, f) in worker_rx {
                let r = f.sync_all();
                drop(f);
                if worker_tx.send((i, r)).is_err() {
                    break;
                }
            }
        });
        Freer {
            file,
            frontier: 0,
            ends: Vec::with_capacity(n),
            sizes: Vec::with_capacity(n),
            names: Vec::with_capacity(n),
            durable: Vec::with_capacity(n),
            head: 0,
            in_flight: 0,
            in_flight_bytes: 0,
            max_bytes: max_pending_bytes(archive_len),
            tx: Some(tx),
            rx,
            worker: Some(worker),
        }
    }

    /// Registers the next entry in on-disk order. `out` is its output file, if any.
    fn push(&mut self, name: String, end: u64, out: Option<File>) {
        let i = self.ends.len();
        let size = end.saturating_sub(self.ends.last().copied().unwrap_or(0));
        self.ends.push(end);
        self.sizes.push(size);
        self.names.push(name);
        match out {
            Some(f) => {
                self.durable.push(false);
                self.in_flight += 1;
                self.in_flight_bytes += size;
                // If the worker is gone, advance() notices because recv() fails.
                let _ = self.tx.as_ref().expect("not finished").send((i, f));
            }
            None => self.durable.push(true),
        }
    }

    /// Collects finished syncs and frees everything that became safe. Blocks while
    /// too much is in flight, or until everything is synced when `all` is set.
    fn advance(&mut self, all: bool) -> Result<(), (String, BoxErr)> {
        loop {
            let must_wait = self.in_flight > 0
                && (all
                    || self.in_flight > Self::MAX_FILES
                    || self.in_flight_bytes > self.max_bytes);
            let msg = if must_wait {
                match self.rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => {
                        let name = self.names.get(self.head).cloned().unwrap_or_default();
                        return Err((name, "sync-thread is onverwacht gestopt".into()));
                    }
                }
            } else {
                self.rx.try_recv().ok()
            };
            let Some((i, r)) = msg else { break };
            if let Err(e) = r {
                return Err((
                    self.names[i].clone(),
                    format!("kon uitgepakt bestand niet naar schijf schrijven: {e}").into(),
                ));
            }
            self.durable[i] = true;
            self.in_flight -= 1;
            self.in_flight_bytes = self.in_flight_bytes.saturating_sub(self.sizes[i]);
        }
        let mut new_end = None;
        while self.head < self.durable.len() && self.durable[self.head] {
            new_end = Some(self.ends[self.head]);
            self.head += 1;
        }
        if let Some(end) = new_end {
            if let Err(e) = self.punch_to(end) {
                return Err((self.names[self.head - 1].clone(), e));
            }
        }
        Ok(())
    }

    fn punch_to(&mut self, end: u64) -> Result<(), BoxErr> {
        if end > self.frontier {
            punch_range(&self.file, punch_start(self.frontier), end)?;
            self.frontier = end;
        }
        Ok(())
    }

    /// Stops the worker after it has synced everything it was given.
    fn finish(mut self) {
        self.tx.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }

    /// Stops after an error: lets pending syncs complete but frees nothing more.
    fn abort(self, entry: String, cause: BoxErr, report: Report) -> Error {
        let freed_up_to = self.frontier;
        self.finish();
        Error::ConsumeAborted {
            entry,
            freed_up_to,
            cause,
            report,
        }
    }
}

/// Archive bytes allowed to wait for output syncs in consume mode: 1/16 of the
/// archive, between 1 and 256 MiB. The consume peak is at most about this much
/// above archive + current entry.
pub fn max_pending_bytes(archive_len: u64) -> u64 {
    (archive_len / 16).clamp(1 << 20, 256 << 20)
}

/// Where to start the next punch. Everything below `frontier` is already zero,
/// so starting lower is harmless. Starting at the frontier itself would leave the
/// allocation unit that straddles it allocated forever, because no single punch
/// would cover that whole unit (NTFS only frees complete units).
fn punch_start(frontier: u64) -> u64 {
    const ALIGN: u64 = 1 << 20;
    frontier & !(ALIGN - 1)
}

/// Number of entries recorded in the end of central directory (zip64 aware),
/// or `None` if it cannot be found.
fn central_directory_count(f: &mut File, len: u64) -> io::Result<Option<u64>> {
    let tail_len = len.min(22 + 65535);
    f.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail)?;
    let Some(pos) = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
    else {
        return Ok(None);
    };
    let count = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]) as u64;
    if count != 0xFFFF {
        return Ok(Some(count));
    }
    // Zip64: the locator sits right before the classic record.
    let eocd_abs = len - tail_len + pos as u64;
    if eocd_abs < 20 {
        return Ok(None);
    }
    let mut loc = [0u8; 20];
    f.seek(SeekFrom::Start(eocd_abs - 20))?;
    f.read_exact(&mut loc)?;
    if loc[0..4] != [0x50, 0x4b, 0x06, 0x07] {
        return Ok(None);
    }
    let z64 = u64::from_le_bytes(loc[8..16].try_into().unwrap());
    let mut rec = [0u8; 40];
    f.seek(SeekFrom::Start(z64))?;
    f.read_exact(&mut rec)?;
    if rec[0..4] != [0x50, 0x4b, 0x06, 0x06] {
        return Ok(None);
    }
    Ok(Some(u64::from_le_bytes(rec[32..40].try_into().unwrap())))
}

fn read_entries<R: Read + Seek>(
    archive: &zip::ZipArchive<R>,
    dest: &Path,
) -> Result<Vec<Entry>, BoxErr> {
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let e = archive.by_index_data(i)?;
        let name = e.name().map(|n| n.into_owned()).unwrap_or_default();
        let kind = if e.is_dir() { Kind::Dir } else { Kind::File };
        let out_path = e.enclosed_name().map(|rel| dest.join(rel));
        let skip = if out_path.is_none() {
            Some("onveilig pad (absoluut of buiten de doelmap), overgeslagen".to_string())
        } else if e.encrypted() {
            Some("versleuteld, wachtwoorden worden niet ondersteund, overgeslagen".to_string())
        } else if e.is_symlink() {
            Some("symbolische link, overgeslagen".to_string())
        } else {
            None
        };
        entries.push(Entry {
            index: i,
            header_start: e.header_start(),
            compressed_size: e.compressed_size(),
            size: if kind == Kind::File { e.size() } else { 0 },
            kind,
            name,
            out_path,
            skip,
        });
    }
    Ok(entries)
}

/// Marks entries that would clash with each other or with existing files.
fn preflight(entries: &mut [Entry], overwrite: bool) {
    // Windows paths are case-insensitive: compare lowercased, '/'-separated keys.
    fn key(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/").to_lowercase()
    }

    let mut dir_keys = HashSet::new();
    for e in entries.iter().filter(|e| e.skip.is_none()) {
        let p = e.out_path.as_ref().unwrap();
        if e.kind == Kind::Dir {
            dir_keys.insert(key(p));
        }
        let mut parent = p.parent();
        while let Some(pp) = parent {
            dir_keys.insert(key(pp));
            parent = pp.parent();
        }
    }

    let mut file_keys = HashSet::new();
    for e in entries.iter_mut().filter(|e| e.skip.is_none()) {
        let p = e.out_path.clone().unwrap();
        let k = key(&p);
        match e.kind {
            Kind::Dir => {
                if p.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                    e.skip = Some("doelpad bestaat al als bestand, overgeslagen".into());
                }
            }
            Kind::File => {
                if dir_keys.contains(&k) {
                    e.skip = Some("naam botst met een map in het archief, overgeslagen".into());
                } else if !file_keys.insert(k) && !overwrite {
                    e.skip = Some(
                        "dubbele naam in het archief, overgeslagen (gebruik --overwrite om de laatste te houden)"
                            .into(),
                    );
                } else if let Ok(m) = p.symlink_metadata() {
                    if m.is_dir() {
                        e.skip = Some("doelpad bestaat al als map, overgeslagen".into());
                    } else if !overwrite {
                        e.skip = Some(
                            "bestaat al in de doelmap, overgeslagen (gebruik --overwrite)".into(),
                        );
                    }
                }
            }
        }
    }
}

fn extract_file<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    out_path: &Path,
    opts: &Options,
    written: &mut u64,
) -> Result<File, BoxErr> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut zf = archive.by_index(index)?;
    let mut out = if opts.overwrite {
        File::create(out_path)?
    } else {
        OpenOptions::new().write(true).create_new(true).open(out_path)?
    };
    let before = *written;
    let result = (|| -> Result<(), BoxErr> {
        // Count bytes as they are written, so the peak measurement stays honest on failure.
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = zf.read(&mut buf)?;
            if n == 0 {
                break;
            }
            io::Write::write_all(&mut out, &buf[..n])?;
            *written += n as u64;
        }
        Ok(())
    })();
    match result {
        // In consume mode the caller syncs the file before freeing its source.
        Ok(()) => Ok(out),
        Err(e) => {
            drop(out);
            let _ = fs::remove_file(out_path);
            *written = before;
            Err(e)
        }
    }
}

/// Returns the absolute offset just past the compressed data of an entry.
///
/// Reads the 30-byte local header at `header_start` for the name and extra
/// field lengths, then adds the compressed size from the central directory.
pub fn data_end(f: &mut File, header_start: u64, compressed_size: u64) -> io::Result<u64> {
    f.seek(SeekFrom::Start(header_start))?;
    let mut h = [0u8; 30];
    f.read_exact(&mut h)?;
    let sig = u32::from_le_bytes([h[0], h[1], h[2], h[3]]);
    if sig != 0x0403_4b50 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "geen lokale zip-header",
        ));
    }
    let name_len = u16::from_le_bytes([h[26], h[27]]) as u64;
    let extra_len = u16::from_le_bytes([h[28], h[29]]) as u64;
    Ok(header_start + 30 + name_len + extra_len + compressed_size)
}

#[cfg(windows)]
fn set_sparse(f: &File) -> Result<(), BoxErr> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            HANDLE(f.as_raw_handle() as *mut c_void),
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )?;
    }
    Ok(())
}

/// Deallocates the byte range [start, end) of a sparse file. The logical size does not change.
#[cfg(windows)]
fn punch_range(f: &File, start: u64, end: u64) -> Result<(), BoxErr> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_ZERO_DATA};

    let info = FILE_ZERO_DATA_INFORMATION {
        FileOffset: start as i64,
        BeyondFinalZero: end as i64,
    };
    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            HANDLE(f.as_raw_handle() as *mut c_void),
            FSCTL_SET_ZERO_DATA,
            Some(&info as *const _ as *const c_void),
            size_of::<FILE_ZERO_DATA_INFORMATION>() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )?;
    }
    Ok(())
}

/// Bytes actually allocated on disk for a file (smaller than the logical size for sparse files).
#[cfg(windows)]
pub fn allocated_size(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(wide.as_ptr()), Some(&mut high)) };
    if low == u32::MAX {
        let err = io::Error::last_os_error();
        if err.raw_os_error().unwrap_or(0) != 0 {
            return Err(err);
        }
    }
    Ok(((high as u64) << 32) | low as u64)
}

/// Linux: files need no sparse flag, but not every file system can punch holes
/// (ext4, xfs, btrfs and tmpfs can). Probe with a punch just past the end of the
/// file: with `FALLOC_FL_KEEP_SIZE` that changes nothing, yet still fails with
/// `EOPNOTSUPP` where hole punching is unsupported. So this check never touches data.
#[cfg(target_os = "linux")]
fn set_sparse(f: &File) -> Result<(), BoxErr> {
    let len = f.metadata()?.len();
    fallocate_punch(f, len, 1)
}

#[cfg(target_os = "linux")]
fn fallocate_punch(f: &File, start: u64, len: u64) -> Result<(), BoxErr> {
    use std::os::unix::io::AsRawFd;
    let r = unsafe {
        libc::fallocate(
            f.as_raw_fd(),
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            start as libc::off_t,
            len as libc::off_t,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().into())
    }
}

/// Deallocates the byte range [start, end). The logical size does not change.
#[cfg(target_os = "linux")]
fn punch_range(f: &File, start: u64, end: u64) -> Result<(), BoxErr> {
    if end > start {
        fallocate_punch(f, start, end - start)?;
    }
    Ok(())
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn set_sparse(_f: &File) -> Result<(), BoxErr> {
    Err("hole punching is alleen geimplementeerd voor Windows en Linux".into())
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn punch_range(_f: &File, _start: u64, _end: u64) -> Result<(), BoxErr> {
    Err("hole punching is alleen geimplementeerd voor Windows en Linux".into())
}

/// Bytes actually allocated on disk (`st_blocks` is in 512-byte units).
#[cfg(unix)]
pub fn allocated_size(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(path)?.blocks() * 512)
}

#[cfg(not(any(windows, unix)))]
pub fn allocated_size(path: &Path) -> io::Result<u64> {
    Ok(fs::metadata(path)?.len())
}
