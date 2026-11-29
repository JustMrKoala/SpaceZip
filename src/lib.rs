//! SpaceZip: a zip and RAR extractor that can free the already processed part of the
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
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub mod context_menu;
pub mod install;
pub mod package;
#[cfg(windows)]
pub mod popup;
#[cfg(windows)]
pub mod setup_ui;
mod rar;
mod seq;
pub mod source;
mod sevenz;
mod tar;
pub use tar::Compression;
#[cfg(windows)]
pub(crate) mod registry;

pub(crate) type BoxErr = Box<dyn std::error::Error + Send + Sync>;

/// Read buffer for the archive (the default 8 KiB means many small reads).
const READ_BUF: usize = 1 << 20;

/// Settings for one extraction run.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Free the archive while extracting and delete it at the end.
    pub consume: bool,
    /// Overwrite files that already exist in the destination.
    pub overwrite: bool,
    /// Allow `consume` on a solid RAR archive. Every file there depends on the
    /// ones before it, so after a failure midway the rest cannot be recovered.
    pub allow_solid: bool,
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
    /// Entries that an earlier, interrupted run had already extracted (their
    /// part of the archive was freed). This run continued after them.
    pub resumed: usize,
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
        /// Whether the remaining entries can still be extracted from what is
        /// left (false for a solid RAR archive).
        rescuable: bool,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Fatal(e) => write!(f, "{e}"),
            Error::Refused(problems) => {
                writeln!(f, "--consume geweigerd, anders kan er data verloren gaan:")?;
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
                rescuable,
            } => {
                writeln!(f, "uitpakken gestopt bij '{entry}': {cause}")?;
                writeln!(
                    f,
                    "LET OP: het archief is al deels vrijgegeven (bytes 0 tot {freed_up_to} zijn gewist)."
                )?;
                if *rescuable {
                    writeln!(
                        f,
                        "{} bestand(en) waren al uitgepakt. De resterende entries zijn nog intact.",
                        report.files
                    )?;
                    write!(
                        f,
                        "Het archief is niet verwijderd. Los de oorzaak op en start dezelfde opdracht opnieuw (zelfde doelmap): spacezip gaat verder waar het stopte. Zonder --consume blijft de rest van het archief staan."
                    )
                } else {
                    writeln!(
                        f,
                        "{} bestand(en) waren al uitgepakt. Dit is een solid archief, een gecomprimeerde stream of een meerdelig archief: de rest is niet meer los uit te pakken.",
                        report.files
                    )?;
                    write!(f, "Het archief is niet verwijderd.")
                }
            }
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
}

/// Metadata per entry, collected up front (zip: central directory, RAR: headers).
pub(crate) struct Entry {
    pub(crate) index: usize,
    pub(crate) header_start: u64,
    pub(crate) compressed_size: u64,
    pub(crate) size: u64,
    pub(crate) kind: Kind,
    pub(crate) name: String,
    pub(crate) out_path: Option<PathBuf>,
    /// Why this entry will not be extracted, decided in the preflight.
    pub(crate) skip: Option<String>,
    /// Already extracted by an earlier run that stopped halfway: its part of
    /// the archive is freed, so it is skipped without a problem.
    pub(crate) done: bool,
}

/// Archive formats SpaceZip can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    Rar,
    SevenZ,
    Tar,
    /// gzip, xz, zstd or bzip2: a compressed tar, or a single compressed file.
    Compressed(Compression),
}

/// Recognises the format by its content, never by the extension. Anything
/// unknown is tried as zip (which also finds a zip behind a stub, as in a
/// self-extracting exe).
pub fn detect_format(archive_path: &Path) -> io::Result<Format> {
    let mut buf = [0u8; 512];
    let mut f = File::open(archive_path)?;
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    let head = &buf[..n];
    Ok(if head.starts_with(b"Rar!\x1a\x07") {
        Format::Rar
    } else if head.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Format::SevenZ
    } else if head.starts_with(b"PK") {
        Format::Zip
    } else if let Some(c) = Compression::sniff(head) {
        Format::Compressed(c)
    } else if tar::looks_like_tar(head) {
        Format::Tar
    } else if n == buf.len() && head.iter().all(|&b| b == 0) && first_data_is_tar(&mut f)? {
        // A tar whose start was freed by an aborted consume run.
        Format::Tar
    } else {
        Format::Zip
    })
}

/// Skips zero blocks (a freed start reads as zeros, and fast) and checks
/// whether the first block with data is a tar header.
fn first_data_is_tar(f: &mut File) -> io::Result<bool> {
    f.seek(SeekFrom::Start(0))?;
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut block = [0u8; 512];
    loop {
        if let Err(e) = r.read_exact(&mut block) {
            return if e.kind() == io::ErrorKind::UnexpectedEof { Ok(false) } else { Err(e) };
        }
        if block.iter().any(|&b| b != 0) {
            return Ok(tar::looks_like_tar(&block));
        }
    }
}

/// Folder name for "extract to folder": the archive name without its
/// archive extensions. `foto.tar.gz`, `foto.7z.001` and `foto.part1.rar` all
/// become `foto`; a single compressed file keeps its own extension
/// (`schijf.img.xz` becomes `schijf.img`).
pub fn folder_name(archive: &Path) -> Option<String> {
    let mut name = archive.file_name()?.to_string_lossy().into_owned();
    let strip = |name: &mut String, exts: &[&str]| -> bool {
        let lower = name.to_lowercase();
        for ext in exts {
            if lower.ends_with(ext) && lower.len() > ext.len() {
                name.truncate(name.len() - ext.len());
                return true;
            }
        }
        false
    };
    if strip(&mut name, &[".001"]) {
        // The split set's own extension follows below.
    }
    if strip(&mut name, &[".tgz", ".txz", ".tzst", ".tbz2", ".tbz", ".zip", ".rar", ".7z", ".tar"]) {
        // RAR sets: foto.part1.rar.
        let lower = name.to_lowercase();
        if let Some(i) = lower.rfind(".part") {
            if lower[i + 5..].chars().all(|c| c.is_ascii_digit()) && lower.len() > i + 5 {
                name.truncate(i);
            }
        }
    } else if strip(&mut name, &[".gz", ".xz", ".zst", ".bz2"]) {
        strip(&mut name, &[".tar"]);
    }
    (!name.is_empty()).then_some(name)
}

/// Extracts `archive_path` (zip, RAR, 7z, tar, compressed tar or a single
/// compressed file) into `dest`.
///
/// `progress` is called after every entry. In normal mode problems with single
/// entries are collected in [`Report::problems`] and extraction continues.
pub fn extract(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    progress: impl FnMut(&Progress),
) -> Result<Report, Error> {
    extract_live(archive_path, dest, opts, progress, None)
}

/// Like [`extract`], and also keeps `live` at the number of bytes written so
/// far while an entry is being written. `progress` only comes after each
/// entry; `live` lets a display move during one big file too.
pub fn extract_live(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    progress: impl FnMut(&Progress),
    live: Option<Arc<AtomicU64>>,
) -> Result<Report, Error> {
    let format = detect_format(archive_path)
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    match format {
        Format::Zip => extract_zip(archive_path, dest, opts, progress, live),
        Format::Rar => rar::extract(archive_path, dest, opts, progress, live),
        Format::SevenZ => sevenz::extract(archive_path, dest, opts, progress, live),
        Format::Tar => tar::extract(archive_path, dest, opts, progress, live, None),
        Format::Compressed(c) => tar::extract(archive_path, dest, opts, progress, live, Some(c)),
    }
}

/// Opens the archive for punching and checks that the file system can do it.
/// Called before the destination is created, so a refusal changes nothing.
pub(crate) fn open_for_punching(archive_path: &Path) -> Result<source::Target, Error> {
    open_parts_for_punching(&source::parts(archive_path))
}

/// Like [`open_for_punching`] for an explicit list of parts (RAR volumes).
pub(crate) fn open_parts_for_punching(parts: &[PathBuf]) -> Result<source::Target, Error> {
    let mut target: Option<source::Target> = None;
    for part in parts {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&part)
            .map_err(|e| Error::Fatal(format!("kan archief niet schrijfbaar openen: {e}").into()))?;
        set_sparse(&f).map_err(|e| {
            Error::Fatal(
                format!(
                    "dit bestandssysteem ondersteunt geen hole punching (nodig: NTFS op Windows, of ext4, xfs, btrfs of tmpfs op Linux): {e}"
                )
                .into(),
            )
        })?;
        let io_err = |e: io::Error| Error::Fatal(e.to_string().into());
        match target.as_mut() {
            None => target = Some(source::Target::single(f, part).map_err(io_err)?),
            Some(t) => t.add(f, part).map_err(io_err)?,
        }
    }
    target.ok_or_else(|| Error::Fatal("archief niet gevonden".into()))
}

fn extract_zip(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    mut progress: impl FnMut(&Progress),
    live: Option<Arc<AtomicU64>>,
) -> Result<Report, Error> {
    let fatal = |e: BoxErr| Error::Fatal(e);

    let archive_len = source::total_len(archive_path)
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let file = source::Concat::open(archive_path)
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let mut archive = zip::ZipArchive::new(BufReader::with_capacity(READ_BUF, file))
        .map_err(|e| Error::Fatal(format!("geen geldig zip-archief: {e}").into()))?;

    let mut entries = read_entries(&archive, dest).map_err(fatal)?;
    // Process in on-disk order so that everything before the current entry is already consumed.
    entries.sort_by_key(|e| e.header_start);

    // A consume run that stopped halfway (crash, power cut, Ctrl+C) left the
    // start of the archive freed. It only freed entries that were safely on
    // disk, so those are done; the rest is extracted again, and a half written
    // file from that run may be overwritten.
    let freed = freed_prefix(archive_path).map_err(|e| fatal(e.into()))?;
    let mut resume = false;
    for e in entries.iter_mut() {
        if e.header_start < freed {
            e.done = true;
            resume = true;
        }
    }
    let opts = &Options { overwrite: opts.overwrite || resume, ..opts.clone() };

    // Second handle for reading local headers, so the zip reader's position is not disturbed.
    let mut header_reader = source::Concat::open(archive_path).map_err(|e| fatal(e.into()))?;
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
    let mut early_problems = Vec::new();
    let resumed = check_done(&mut entries, &mut early_problems)?;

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
        for (e, end) in entries.iter().zip(&ends).filter(|(e, _)| !e.done) {
            if let Err(reason) = end {
                refused.push(Problem {
                    name: e.name.clone(),
                    reason: reason.clone(),
                });
            }
        }
        // Ranges must not overlap, otherwise freeing one entry would destroy the next.
        for i in 1..entries.len() {
            if entries[i - 1].done {
                continue;
            }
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
        Some(open_for_punching(archive_path)?)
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
    report.problems.extend(early_problems);
    report.resumed = resumed;
    // In normal mode the archive is untouched: count its logical size (Linux
    // would otherwise round up to whole blocks and make the peak exceed A+B).
    let mut allocated = if opts.consume {
        source::allocated(archive_path).unwrap_or(archive_len)
    } else {
        archive_len
    };
    report.peak = allocated;
    let mut freer = punch_handle.map(|f| {
        let mut fr = Freer::new(f, archive_len, entries.len());
        fr.start_at(freed);
        fr
    });

    for (i, e) in entries.iter().enumerate() {
        if e.done {
            progress(&Progress {
                done: i + 1,
                total: entries.len(),
                name: &e.name,
                written: report.written,
                total_bytes,
                archive_allocated: allocated,
            });
            continue;
        }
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
                    extract_file(&mut archive, e.index, out_path, opts, &mut report.written, live.as_deref()).map(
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
            allocated = source::allocated(archive_path).unwrap_or(allocated);
            report.peak = report.peak.max(allocated + report.written);
            if let Err((name, cause)) = fr.advance(false) {
                return Err(freer.take().unwrap().abort(name, cause, report));
            }
            allocated = source::allocated(archive_path).unwrap_or(allocated);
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
        if let Err(cause) = fr.punch_rest(archive_len) {
            return Err(fr.abort("(central directory)".into(), cause, report));
        }
        report.final_allocated = source::allocated(archive_path).ok();
        fr.finish();
        drop(archive);
        drop(header_reader);
        // Problems cannot occur here (consume mode aborts on them), but stay safe.
        if report.problems.is_empty() {
            source::remove(archive_path).map_err(|e| Error::ConsumeAborted {
                entry: "(verwijderen)".into(),
                freed_up_to: archive_len,
                cause: format!("alles is uitgepakt, maar het lege archief kon niet worden verwijderd: {e}").into(),
                report: report.clone(),
                rescuable: true,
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
///
/// Two ways to free an entry: contiguously from the frontier up to its end (zip,
/// whose central directory at the end is all a later rescue run needs), or only
/// its data range, leaving the header in front of it in place (RAR, whose
/// reader parses every header from the start). In the second mode the headers
/// are freed by [`Freer::punch_rest`] at the very end.
pub(crate) struct Freer {
    file: source::Target,
    frontier: u64,
    /// Per entry, in on-disk order.
    ends: Vec<u64>,
    /// Start of the entry's data when only the data is freed (headers kept).
    starts: Vec<Option<u64>>,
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

    pub(crate) fn new(file: source::Target, archive_len: u64, n: usize) -> Freer {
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
            starts: Vec::with_capacity(n),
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

    /// Everything before `offset` was freed by an earlier run.
    pub(crate) fn start_at(&mut self, offset: u64) {
        self.frontier = self.frontier.max(offset);
    }

    /// Registers the next entry in on-disk order. `out` is its output file, if any.
    /// Frees contiguously from the frontier up to `end`.
    pub(crate) fn push(&mut self, name: String, end: u64, out: Option<File>) {
        self.push_inner(name, None, end, out)
    }

    /// Like [`Freer::push`], but frees only `data_start..end` and keeps what lies
    /// before it (the entry's header).
    pub(crate) fn push_data(&mut self, name: String, data_start: u64, end: u64, out: Option<File>) {
        self.push_inner(name, Some(data_start), end, out)
    }

    fn push_inner(&mut self, name: String, start: Option<u64>, end: u64, out: Option<File>) {
        let i = self.ends.len();
        let size = end.saturating_sub(self.ends.last().copied().unwrap_or(0));
        self.ends.push(end);
        self.starts.push(start);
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
    pub(crate) fn advance(&mut self, all: bool) -> Result<(), (String, BoxErr)> {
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
            let i = self.head;
            match self.starts[i] {
                None => new_end = Some(self.ends[i]),
                Some(start) => {
                    if let Some(end) = new_end.take() {
                        self.punch_to(end).map_err(|e| (self.names[i].clone(), e))?;
                    }
                    if self.ends[i] > start {
                        let end = self.ends[i];
                        self.file.punch(start, end).map_err(|e| (self.names[i].clone(), e))?;
                    }
                    self.frontier = self.frontier.max(self.ends[i]);
                }
            }
            self.head += 1;
        }
        if let Some(end) = new_end {
            if let Err(e) = self.punch_to(end) {
                return Err((self.names[self.head - 1].clone(), e));
            }
        }
        Ok(())
    }

    /// Frees everything that is left once all entries are out: from the frontier
    /// to `len`, or the whole file when headers were kept.
    pub(crate) fn punch_rest(&mut self, len: u64) -> Result<(), BoxErr> {
        if self.starts.iter().any(Option::is_some) {
            self.file.punch(0, len)?;
            self.frontier = len;
            Ok(())
        } else {
            self.punch_to(len)
        }
    }

    /// Frees exactly `start..end` (never below the frontier), without reaching
    /// back to an aligned start: for formats whose header must stay.
    pub(crate) fn punch_data(&mut self, start: u64, end: u64) -> Result<(), BoxErr> {
        let start = start.max(self.frontier);
        if end > start {
            self.file.punch(start, end)?;
            self.frontier = end;
        }
        Ok(())
    }

    pub(crate) fn punch_to(&mut self, end: u64) -> Result<(), BoxErr> {
        if end > self.frontier {
            self.file.punch(punch_start(self.frontier), end)?;
            self.frontier = end;
        }
        Ok(())
    }

    /// Stops the worker after it has synced everything it was given.
    pub(crate) fn finish(mut self) {
        self.tx.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }

    /// Stops after an error: lets pending syncs complete but frees nothing more.
    pub(crate) fn abort(self, entry: String, cause: BoxErr, report: Report) -> Error {
        self.abort_with(entry, cause, report, true)
    }

    pub(crate) fn abort_with(
        self,
        entry: String,
        cause: BoxErr,
        report: Report,
        rescuable: bool,
    ) -> Error {
        let freed_up_to = self.frontier;
        self.finish();
        Error::ConsumeAborted {
            entry,
            freed_up_to,
            cause,
            report,
            rescuable,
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
fn central_directory_count<R: Read + Seek>(f: &mut R, len: u64) -> io::Result<Option<u64>> {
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
            done: false,
        });
    }
    Ok(entries)
}

/// Offset of the first byte that is not zero: how much of the start of the
/// archive an earlier consume run freed. Freed ranges read as zeros, quickly.
pub(crate) fn freed_prefix(archive_path: &Path) -> io::Result<u64> {
    let mut r = BufReader::with_capacity(1 << 20, source::Concat::open(archive_path)?);
    let mut pos = 0u64;
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(pos);
        }
        if let Some(i) = buf.iter().position(|&b| b != 0) {
            return Ok(pos + i as u64);
        }
        let n = buf.len();
        pos += n as u64;
        r.consume(n);
    }
}

/// Whether the archive has freed holes (allocated less than its length), the
/// sign of an earlier consume run. A normal file never has them.
pub(crate) fn has_holes(archive_path: &Path) -> bool {
    match (source::allocated(archive_path), source::total_len(archive_path)) {
        (Ok(a), Ok(l)) => a < l,
        _ => false,
    }
}

/// Whether `start..end` of the archive is all zeros (freed by an earlier
/// run). Stops at the first other byte, so data that is still there costs
/// almost nothing to check.
pub(crate) fn range_is_zero(archive_path: &Path, start: u64, end: u64) -> io::Result<bool> {
    if end <= start {
        return Ok(false);
    }
    let mut f = source::Concat::open(archive_path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut r = BufReader::with_capacity(1 << 20, f.take(end - start));
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(true);
        }
        if buf.iter().any(|&b| b != 0) {
            return Ok(false);
        }
        let n = buf.len();
        r.consume(n);
    }
}

/// After an interrupted run: entries marked `done` must be in the folder
/// already. Returns how many are, and records the ones that are missing.
/// Refuses when none of them is there, since then this is not the folder the
/// earlier run extracted to.
pub(crate) fn check_done(entries: &mut [Entry], problems: &mut Vec<Problem>) -> Result<usize, Error> {
    let mut found = 0;
    let mut missing = 0;
    for e in entries.iter_mut().filter(|e| e.done) {
        e.skip = None;
        let present = match (&e.out_path, e.kind) {
            (Some(p), Kind::File) => p.is_file(),
            (Some(p), Kind::Dir) => p.is_dir(),
            (None, _) => false,
        };
        if present {
            found += 1;
        } else {
            missing += 1;
            problems.push(Problem {
                name: e.name.clone(),
                reason: "al vrijgegeven door een eerdere run, maar niet gevonden in de doelmap".into(),
            });
        }
    }
    if found == 0 && missing > 0 {
        return Err(Error::Fatal(
            "dit archief is al deels uitgepakt door een eerdere run die halverwege stopte; geef dezelfde doelmap op om verder te gaan"
                .into(),
        ));
    }
    Ok(found + missing)
}

/// Marks entries that would clash with each other or with existing files.
pub(crate) fn preflight(entries: &mut [Entry], overwrite: bool) {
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
    live: Option<&AtomicU64>,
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
            if let Some(l) = live {
                l.store(*written, Ordering::Relaxed);
            }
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
            if let Some(l) = live {
                l.store(before, Ordering::Relaxed);
            }
            Err(e)
        }
    }
}

/// Returns the absolute offset just past the compressed data of an entry.
///
/// Reads the 30-byte local header at `header_start` for the name and extra
/// field lengths, then adds the compressed size from the central directory.
pub fn data_end<R: Read + Seek>(f: &mut R, header_start: u64, compressed_size: u64) -> io::Result<u64> {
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
pub(crate) fn punch_range(f: &File, start: u64, end: u64) -> Result<(), BoxErr> {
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
pub(crate) fn punch_range(f: &File, start: u64, end: u64) -> Result<(), BoxErr> {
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
pub(crate) fn punch_range(_f: &File, _start: u64, _end: u64) -> Result<(), BoxErr> {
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

#[cfg(test)]
mod folder_name_tests {
    use super::folder_name;
    use std::path::Path;

    #[test]
    fn strips_archive_extensions() {
        let f = |s: &str| folder_name(Path::new(s)).unwrap();
        assert_eq!(f("foto.zip"), "foto");
        assert_eq!(f("foto.tar.gz"), "foto");
        assert_eq!(f("foto.TGZ"), "foto");
        assert_eq!(f("foto.7z.001"), "foto");
        assert_eq!(f("foto.part1.rar"), "foto");
        assert_eq!(f("foto.part"), "foto.part");
        assert_eq!(f("schijf.img.xz"), "schijf.img");
        assert_eq!(f("v1.2.zip"), "v1.2");
        assert_eq!(f(".zip"), ".zip");
        assert_eq!(f("geen-extensie"), "geen-extensie");
    }
}
