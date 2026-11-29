//! RAR support (RAR 1.3 to RAR 7), decoded by the pure-Rust `rars` crate.
//!
//! A RAR archive stores each file as a header followed by its packed data, in
//! order. `rars` parses all headers up front and then, during extraction,
//! reads exactly each member's data range, front to back, and never reads an
//! earlier part again. Its callback for member i+1 runs only after member i is
//! fully read and its checksum verified. That gives the same scheme as zip:
//! once member i is verified and synced to disk, the archive up to the end of
//! its data can be freed.
//!
//! Solid archives decode every member against the ones before it. Freeing
//! still works front to back (the history lives in memory), but if anything
//! fails midway the remaining members can no longer be decoded. So consume
//! mode on a solid archive needs `Options::allow_solid`.
//!
//! Multi-volume sets are read as one long file: each file is freed up to the
//! end of its last piece, and a volume is deleted as soon as all of it is
//! freed. A later run cannot start from the middle of a set, so a failure
//! there is not rescuable and consume mode needs `--allow-solid`.
//!
//! Not supported with consume (refused before anything changes): RAR 1.3/1.4,
//! and archives whose member list does not line up with the headers.

use std::cell::{Cell, RefCell};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rars::{Archive, ArchiveFamily, ArchiveMember, ArchiveReadOptions, ArchiveReader, ExtractionDecision, ExtractionErrorAction};

use crate::{BoxErr, Entry, Error, Freer, Kind, Options, Problem, Progress, Report, allocated_size, check_done, has_holes, open_parts_for_punching, preflight, range_is_zero};

/// Turns an archive name into a relative path inside the destination, or
/// `None` if it would escape (`..`), names a drive or a stream (`:`), or is empty.
/// A leading separator is dropped, as the zip side does.
pub(crate) fn safe_relative(name: &str) -> Option<PathBuf> {
    if name.contains('\0') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return None,
            p if p.contains(':') => return None,
            p => out.push(p),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn is_symlink(m: &ArchiveMember) -> bool {
    if m.meta.is_redirection {
        return true;
    }
    let unix = match m.meta.family {
        ArchiveFamily::Rar50Plus => m.meta.host_os == Some(1),
        ArchiveFamily::Rar15To40 => m.meta.host_os == Some(3),
        _ => false,
    };
    unix && m.meta.file_attr & 0o170000 == 0o120000
}

fn display_name(m: &ArchiveMember) -> String {
    match m.decoded_name(None) {
        Ok(n) => String::from_utf8_lossy(&n).into_owned(),
        Err(_) => m.meta.name_lossy(),
    }
}

/// Where one file member lies in the archive.
struct Span {
    header: u64,
    data_start: u64,
    data_end: u64,
    name: Vec<u8>,
}

/// Per file member in header order, from the format-specific headers.
fn header_ranges(archive: &Archive) -> Option<Vec<Span>> {
    if let Some(a) = archive.as_rar50() {
        return Some(
            a.files()
                .map(|h| Span {
                    header: h.block.offset as u64,
                    data_start: h.block.data_range.start as u64,
                    data_end: h.block.data_range.end as u64,
                    name: h.name.clone(),
                })
                .collect(),
        );
    }
    if let Some(a) = archive.as_rar15_40() {
        return Some(
            a.files()
                .map(|h| Span {
                    header: h.block.offset as u64,
                    data_start: h.packed_range.start as u64,
                    data_end: h.packed_range.end as u64,
                    name: h.name.clone(),
                })
                .collect(),
        );
    }
    None
}

fn read_options() -> ArchiveReadOptions<'static> {
    ArchiveReadOptions::default()
}

fn open_archive(path: &Path) -> Result<Archive, Error> {
    let file = File::open(path).map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    ArchiveReader::read_reader_with_options(file, read_options()).map_err(|e| {
        Error::Fatal(
            format!(
                "kan RAR-archief niet lezen: {e} (versleutelde bestandsnamen, rar -hp, worden niet ondersteund)"
            )
            .into(),
        )
    })
}

/// The later volumes of a set, opened in order, until the next one is missing.
fn later_volumes(first: &Archive, first_path: &Path) -> Result<Vec<(PathBuf, Archive)>, Error> {
    let mut out = Vec::new();
    for index in 1.. {
        let Some(p) = first.volume_path(first_path, index) else { break };
        if !p.exists() {
            break;
        }
        let a = open_archive(&p)?;
        out.push((p, a));
    }
    Ok(out)
}

fn make_entries(members: &[ArchiveMember], dest: &Path) -> Vec<Entry> {
    members
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let name = display_name(m);
            let out_path = safe_relative(&name).map(|rel| dest.join(rel));
            let kind = if m.meta.is_directory { Kind::Dir } else { Kind::File };
            let skip = if out_path.is_none() {
                Some("onveilig pad (absoluut of buiten de doelmap), overgeslagen".to_string())
            } else if m.meta.is_encrypted {
                Some("versleuteld, wachtwoorden worden niet ondersteund, overgeslagen".to_string())
            } else if is_symlink(m) {
                Some("symbolische link of verwijzing, overgeslagen".to_string())
            } else {
                None
            };
            Entry {
                index: i,
                header_start: 0,
                compressed_size: m.meta.packed_size,
                size: if kind == Kind::File { m.meta.unpacked_size } else { 0 },
                kind,
                name,
                out_path,
                skip,
                done: false,
            }
        })
        .collect()
}

/// Counts what `rars` writes, so the size can be checked and the peak measured.
struct Counting {
    file: File,
    mine: Rc<Cell<u64>>,
    total: Rc<Cell<u64>>,
    live: Option<Arc<AtomicU64>>,
}

impl Write for Counting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.mine.set(self.mine.get() + n as u64);
        self.total.set(self.total.get() + n as u64);
        if let Some(l) = &self.live {
            l.store(self.total.get(), Ordering::Relaxed);
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

struct Pending {
    index: usize,
    path: PathBuf,
    /// Second handle to the output, kept to sync it after `rars` lets go of its own.
    file: File,
    written: Rc<Cell<u64>>,
}

/// Everything the extraction callbacks share.
struct State<'a, P: FnMut(&Progress)> {
    entries: Vec<Entry>,
    raw_names: Vec<Vec<u8>>,
    /// Per entry: the data range that may be freed once it is out.
    spans: Vec<(u64, u64)>,
    next: usize,
    pending: Option<Pending>,
    report: Report,
    written: Rc<Cell<u64>>,
    freer: Option<Freer>,
    allocated: u64,
    /// The archive, or every volume of a set.
    paths: &'a [PathBuf],
    /// Free everything up to an entry's end (volume sets) instead of only its data.
    contiguous: bool,
    overwrite: bool,
    total_bytes: u64,
    progress: P,
    live: Option<Arc<AtomicU64>>,
    /// Our own error that made a callback fail, reported instead of the rars error.
    failed: Option<(String, BoxErr)>,
}

impl<P: FnMut(&Progress)> State<'_, P> {
    fn after_entry(&mut self, i: usize) -> Result<(), (String, BoxErr)> {
        let written = self.written.get();
        if let Some(fr) = self.freer.as_mut() {
            self.allocated = allocated_all(self.paths).unwrap_or(self.allocated);
            self.report.peak = self.report.peak.max(self.allocated + written);
            fr.advance(false)?;
            self.allocated = allocated_all(self.paths).unwrap_or(self.allocated);
        } else {
            self.report.peak = self.report.peak.max(self.allocated + written);
        }
        (self.progress)(&Progress {
            done: i + 1,
            total: self.entries.len(),
            name: &self.entries[i].name,
            written,
            total_bytes: self.total_bytes,
            archive_allocated: self.allocated,
        });
        Ok(())
    }

    /// The previous member is complete and verified once `rars` moves on.
    fn finish_pending(&mut self) -> Result<(), (String, BoxErr)> {
        let Some(p) = self.pending.take() else { return Ok(()) };
        let e = &self.entries[p.index];
        if p.written.get() != e.size {
            let msg = format!("onvolledig geschreven: {} van {} bytes", p.written.get(), e.size);
            return Err((e.name.clone(), msg.into()));
        }
        self.report.files += 1;
        if let Some(fr) = self.freer.as_mut() {
            let (start, end) = self.spans[p.index];
            if self.contiguous {
                fr.push(e.name.clone(), end, Some(p.file));
            } else {
                fr.push_data(e.name.clone(), start, end, Some(p.file));
            }
        }
        self.after_entry(p.index)
    }

    /// Removes the output of a member that failed and records why.
    fn fail_pending(&mut self, why: String) {
        if let Some(p) = self.pending.take() {
            drop(p.file);
            let _ = fs::remove_file(&p.path);
            self.written.set(self.written.get() - p.written.get());
            let name = self.entries[p.index].name.clone();
            self.report.problems.push(Problem { name, reason: why });
        }
    }

    /// Called when `rars` reaches the next member. `None` means: do not extract it.
    fn begin(&mut self, raw_name: &[u8]) -> Result<Option<Box<dyn Write>>, (String, BoxErr)> {
        self.finish_pending()?;
        let i = self.next;
        self.next += 1;
        if i >= self.entries.len() || self.raw_names[i] != raw_name {
            let name = String::from_utf8_lossy(raw_name).into_owned();
            return Err((name, "volgorde van de entries wijkt af van de headers".into()));
        }
        let e = &self.entries[i];
        if e.done {
            // Extracted by an earlier run; rars skips its (freed) data.
            if let Some(fr) = self.freer.as_mut() {
                let (start, end) = self.spans[i];
                fr.push_data(e.name.clone(), start, end, None);
            }
            self.after_entry(i)?;
            return Ok(None);
        }
        if let Some(reason) = &e.skip {
            self.report.problems.push(Problem {
                name: e.name.clone(),
                reason: reason.clone(),
            });
            self.after_entry(i)?;
            return Ok(None);
        }
        let out_path = e.out_path.clone().expect("preflight marks entries without a safe path");
        if e.kind == Kind::Dir {
            if let Err(err) = fs::create_dir_all(&out_path) {
                let name = e.name.clone();
                if self.freer.is_some() {
                    return Err((name, err.into()));
                }
                self.report.problems.push(Problem { name, reason: err.to_string() });
            } else {
                self.report.dirs += 1;
            }
            if let Some(fr) = self.freer.as_mut() {
                let (start, end) = self.spans[i];
                if self.contiguous {
                    fr.push(e.name.clone(), end, None);
                } else {
                    fr.push_data(e.name.clone(), start, end, None);
                }
            }
            self.after_entry(i)?;
            return Ok(None);
        }
        let opened = (|| -> io::Result<(File, File)> {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let f = if self.overwrite {
                File::create(&out_path)?
            } else {
                OpenOptions::new().write(true).create_new(true).open(&out_path)?
            };
            let dup = f.try_clone()?;
            Ok((f, dup))
        })();
        let (f, dup) = match opened {
            Ok(x) => x,
            Err(err) => {
                let name = e.name.clone();
                if self.freer.is_some() {
                    return Err((name, err.into()));
                }
                self.report.problems.push(Problem { name, reason: err.to_string() });
                self.after_entry(i)?;
                return Ok(None);
            }
        };
        let mine = Rc::new(Cell::new(0));
        self.pending = Some(Pending {
            index: i,
            path: out_path,
            file: dup,
            written: mine.clone(),
        });
        Ok(Some(Box::new(Counting {
            file: f,
            mine,
            total: self.written.clone(),
            live: self.live.clone(),
        })))
    }

    fn current_name(&self) -> String {
        self.pending
            .as_ref()
            .map(|p| self.entries[p.index].name.clone())
            .or_else(|| self.entries.get(self.next.saturating_sub(1)).map(|e| e.name.clone()))
            .unwrap_or_else(|| "(archief)".into())
    }
}

/// Bytes still allocated by the archive's files (deleted volumes count as zero).
fn allocated_all(paths: &[PathBuf]) -> io::Result<u64> {
    let mut sum = 0;
    for p in paths {
        match allocated_size(p) {
            Ok(n) => sum += n,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(sum)
}

/// For a volume set: per entry (by raw name), where its last piece ends,
/// counted over all volumes as one long file.
fn volume_ends(first: &Archive, first_len: u64, volumes: &[(PathBuf, Archive)]) -> Option<Vec<(Vec<u8>, u64)>> {
    let mut out: Vec<(Vec<u8>, u64)> = Vec::new();
    let mut start = 0u64;
    let all = std::iter::once((first, first_len)).chain(
        volumes.iter().map(|(p, a)| (a, fs::metadata(p).map(|m| m.len()).unwrap_or(0))),
    );
    for (a, len) in all {
        for s in header_ranges(a)? {
            if s.data_end > len {
                return None;
            }
            let end = start + s.data_end;
            match out.iter_mut().find(|(n, _)| *n == s.name) {
                Some(x) => x.1 = x.1.max(end),
                None => out.push((s.name, end)),
            }
        }
        start += len;
    }
    Some(out)
}

fn to_rars(e: &BoxErr) -> rars::Error {
    rars::Error::from(io::Error::other(e.to_string()))
}

pub(crate) fn extract(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    progress: impl FnMut(&Progress),
    live: Option<Arc<AtomicU64>>,
) -> Result<Report, Error> {
    let archive = open_archive(archive_path)?;
    let volumes = if archive.is_volume() {
        later_volumes(&archive, archive_path)?
    } else {
        Vec::new()
    };

    // Members of the whole set; a member continued from the previous volume is the same file.
    let mut members: Vec<ArchiveMember> = archive.members().collect();
    for (_, v) in &volumes {
        members.extend(v.members().filter(|m| !m.meta.is_split_before));
    }
    let mut entries = make_entries(&members, dest);

    let archive_len = fs::metadata(archive_path).map(|m| m.len()).unwrap_or(0)
        + volumes.iter().map(|(p, _)| fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum::<u64>();
    let solid = members.iter().any(|m| m.is_solid());
    // After a failure halfway, only a single non-solid archive can be extracted again.
    let rescuable = !solid && volumes.is_empty();

    let ranges = header_ranges(&archive);
    let first_len = fs::metadata(archive_path).map(|m| m.len()).unwrap_or(0);
    let ends = if volumes.is_empty() { None } else { volume_ends(&archive, first_len, &volumes) };
    let spans: Vec<(u64, u64)> = match (&ends, &ranges) {
        (Some(ends), _) => members
            .iter()
            .map(|m| ends.iter().find(|(n, _)| *n == m.meta.name).map(|x| (0, x.1)).unwrap_or((0, 0)))
            .collect(),
        (None, Some(r)) if volumes.is_empty() && r.len() == members.len() => {
            r.iter().map(|x| (x.data_start, x.data_end)).collect()
        }
        _ => vec![(0, 0); members.len()],
    };
    let mut paths = vec![archive_path.to_path_buf()];
    paths.extend(volumes.iter().map(|(p, _)| p.clone()));

    // After an interrupted consume run (see the zip side): an entry whose data
    // is already freed was safely extracted. Only looked for when the archive
    // has holes, so a normal archive with a stored file of zeros is never
    // taken for a half consumed one.
    let mut resume = false;
    if volumes.is_empty() && !solid && has_holes(archive_path) {
        for (e, &(s, end)) in entries.iter_mut().zip(&spans) {
            if range_is_zero(archive_path, s, end).unwrap_or(false) {
                e.done = true;
                resume = true;
            }
        }
    }
    let overwrite = opts.overwrite || resume;
    preflight(&mut entries, overwrite);
    let mut early_problems = Vec::new();
    let resumed = check_done(&mut entries, &mut early_problems)?;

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
        let whole = |reason: &str| Problem {
            name: "(archief)".into(),
            reason: reason.into(),
        };
        if !volumes.is_empty() && !opts.allow_solid {
            refused.push(whole(
                "meerdelig archief: bij een fout halverwege is de rest niet meer te redden (gebruik --allow-solid als je dat risico accepteert)",
            ));
        }
        if archive.is_volume() && volumes.is_empty() {
            refused.push(whole("de volgende delen van dit meerdelige archief ontbreken"));
        }
        if !volumes.is_empty() {
            let ok = ends.as_ref().is_some_and(|e| {
                members.iter().all(|m| e.iter().any(|(n, _)| *n == m.meta.name))
                    && spans.windows(2).all(|w| w[0].1 <= w[1].1)
            });
            if !ok {
                refused.push(whole("de delen van het archief komen niet overeen met de headers"));
            }
        }
        if archive.family() == ArchiveFamily::Rar13 {
            refused.push(whole("RAR 1.3/1.4 wordt met --consume niet ondersteund"));
        }
        if solid && !opts.allow_solid {
            refused.push(whole(
                "solid archief: bij een fout halverwege zijn de resterende bestanden niet meer te redden (gebruik --allow-solid als je dat risico accepteert)",
            ));
        }
        match &ranges {
            _ if !volumes.is_empty() => {}
            Some(r)
                if r.len() == members.len()
                    && r.iter().zip(&members).all(|(h, m)| h.name == m.meta.name) =>
            {
                for i in 0..r.len() {
                    let s = &r[i];
                    let next_header = r.get(i + 1).map(|x| x.header).unwrap_or(archive_len);
                    let ok = s.header < s.data_start
                        && s.data_start <= s.data_end
                        && s.data_end <= next_header
                        && s.data_end <= archive_len;
                    if !ok {
                        refused.push(Problem {
                            name: entries[i].name.clone(),
                            reason: "onverwachte ligging van de data in het archief".into(),
                        });
                    }
                }
            }
            _ => refused.push(whole("de entries komen niet overeen met de headers")),
        }
        if !refused.is_empty() {
            return Err(Error::Refused(refused));
        }
    }

    let punch_handle = if opts.consume { Some(open_parts_for_punching(&paths)?) } else { None };
    fs::create_dir_all(dest).map_err(|e| Error::Fatal(format!("kan doelmap niet maken: {e}").into()))?;

    let total_bytes = entries.iter().map(|e| e.size).sum();
    let allocated = if opts.consume {
        allocated_all(&paths).unwrap_or(archive_len)
    } else {
        archive_len
    };
    let state = RefCell::new(State {
        raw_names: members.iter().map(|m| m.meta.name.clone()).collect(),
        report: Report {
            entries: entries.len(),
            archive_len,
            peak: allocated,
            problems: early_problems,
            resumed,
            ..Default::default()
        },
        entries,
        spans,
        next: 0,
        pending: None,
        written: Rc::new(Cell::new(0)),
        freer: punch_handle.map(|f| Freer::new(f, archive_len, members.len())),
        allocated,
        paths: &paths,
        contiguous: !volumes.is_empty(),
        overwrite,
        total_bytes,
        progress,
        live,
        failed: None,
    });

    let result: rars::Result<()> = if volumes.is_empty() {
        let decide = |m: &ArchiveMember| -> rars::Result<ExtractionDecision> {
            let mut s = state.borrow_mut();
            match s.begin(&m.meta.name) {
                Ok(Some(w)) => Ok(ExtractionDecision::Extract(w)),
                Ok(None) => Ok(ExtractionDecision::Skip),
                Err(e) => {
                    let r = to_rars(&e.1);
                    s.failed = Some(e);
                    Err(r)
                }
            }
        };
        if opts.consume {
            archive.extract_with_control(read_options(), decide).map(|_| ())
        } else {
            // Normal mode: a damaged member is reported and the rest continues
            // (rars refuses to continue where that is impossible, e.g. solid).
            let on_error = |_m: &ArchiveMember, err: &rars::Error| -> rars::Result<ExtractionErrorAction> {
                let mut s = state.borrow_mut();
                if s.failed.is_some() {
                    return Ok(ExtractionErrorAction::Abort);
                }
                s.fail_pending(err.to_string());
                Ok(ExtractionErrorAction::Continue)
            };
            archive
                .extract_with_control_and_errors(read_options(), decide, on_error)
                .map(|_| ())
        }
    } else {
        // Multi-volume (normal mode only): rars pulls the later volumes as it needs them.
        let open = |meta: &rars::ExtractedEntryMeta| -> rars::Result<Box<dyn Write>> {
            let mut s = state.borrow_mut();
            match s.begin(&meta.name) {
                Ok(Some(w)) => Ok(w),
                Ok(None) => Ok(Box::new(io::sink())),
                Err(e) => {
                    let r = to_rars(&e.1);
                    s.failed = Some(e);
                    Err(r)
                }
            }
        };
        let later = volumes.into_iter().map(|(_, a)| Ok(a));
        archive.extract_with_volumes(later, read_options(), open)
    };

    let mut s = state.into_inner();
    let outcome: Result<(), (String, BoxErr)> = match result {
        Ok(()) => s.finish_pending(),
        Err(e) => Err(s.failed.take().unwrap_or_else(|| (s.current_name(), Box::new(e)))),
    };

    if let Err((name, cause)) = outcome {
        if let Some(fr) = s.freer.take() {
            // Remove the half-written member; its source bytes were not freed.
            if let Some(p) = s.pending.take() {
                drop(p.file);
                let _ = fs::remove_file(&p.path);
                s.written.set(s.written.get() - p.written.get());
            }
            s.report.written = s.written.get();
            return Err(fr.abort_with(name, cause, s.report, rescuable));
        }
        s.fail_pending(cause.to_string());
        let missing = s.entries.len().saturating_sub(s.next);
        s.report.problems.push(Problem {
            name,
            reason: format!("uitpakken gestopt: {cause}"),
        });
        if missing > 0 {
            s.report.problems.push(Problem {
                name: "(archief)".into(),
                reason: format!("{missing} entr{} niet meer uitgepakt", if missing == 1 { "y" } else { "ies" }),
            });
        }
    }
    s.report.written = s.written.get();

    if let Some(mut fr) = s.freer.take() {
        if let Err((name, cause)) = fr.advance(true) {
            return Err(fr.abort_with(name, cause, s.report, rescuable));
        }
        if let Err(cause) = fr.punch_rest(archive_len) {
            return Err(fr.abort_with("(einde van het archief)".into(), cause, s.report, rescuable));
        }
        s.report.final_allocated = allocated_all(&paths).ok();
        fr.finish();
        drop(archive);
        if s.report.problems.is_empty() {
            paths
                .iter()
                .try_for_each(|p| match fs::remove_file(p) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                })
                .map_err(|e| Error::ConsumeAborted {
                entry: "(verwijderen)".into(),
                freed_up_to: archive_len,
                cause: format!("alles is uitgepakt, maar het lege archief kon niet worden verwijderd: {e}").into(),
                report: s.report.clone(),
                rescuable: true,
            })?;
            s.report.archive_deleted = true;
        }
    }
    Ok(s.report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_relative_paths() {
        assert_eq!(safe_relative("a/b.txt"), Some(PathBuf::from("a").join("b.txt")));
        assert_eq!(safe_relative(r"a\b.txt"), Some(PathBuf::from("a").join("b.txt")));
        assert_eq!(safe_relative("/abs.txt"), Some(PathBuf::from("abs.txt")));
        assert_eq!(safe_relative("a/./b"), Some(PathBuf::from("a").join("b")));
        for bad in ["../x", r"a\..\..\x", "C:/x", "x:stream", "", "/", "a\0b"] {
            assert_eq!(safe_relative(bad), None, "{bad:?}");
        }
    }
}
