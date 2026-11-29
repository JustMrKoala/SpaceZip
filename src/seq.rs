//! Shared driver for archives that SpaceZip reads front to back in its own
//! loop: tar (plain and compressed), single compressed files and 7z.
//!
//! The format module lists the entries first (so the preflight sees all of
//! them, as with zip and RAR), checks whether consume mode may start, and then
//! hands every entry in order to [`Run::entry`]. That writes the file, tells the
//! [`Freer`] which part of the archive the entry releases, measures the peak
//! and reports progress.
//!
//! Two ways an entry releases the archive:
//! * [`Free::To`]: everything up to an offset (tar, where nothing before an
//!   entry is needed again; compressed streams, where the decoder has already
//!   read it),
//! * [`Free::Data`]: one range, keeping what lies before it (7z, whose
//!   signature header at the start must stay readable).
//!
//! Streams cannot be decoded from the middle, so a failure halfway leaves the
//! rest of a compressed stream unusable anyway. For those the format module
//! passes a `mid` position: during a big file the archive is then also freed
//! up to where the decoder has read, every [`checkpoint`] bytes, after the
//! output so far is synced. A single huge `.xz` therefore needs no room for a
//! second copy either.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{BoxErr, Entry, Error, Freer, Kind, Options, Problem, Progress, Report, open_for_punching};

/// Output bytes between two frees in the middle of one big file. The tests
/// lower it with `SPACEZIP_TEST_CHECKPOINT`, to try it on small files.
pub(crate) fn checkpoint() -> u64 {
    static C: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *C.get_or_init(|| {
        std::env::var("SPACEZIP_TEST_CHECKPOINT").ok().and_then(|v| v.parse().ok()).unwrap_or(256 << 20)
    })
}

/// What an entry releases once it is safely on disk.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Free {
    /// Nothing (no data of its own in the archive).
    Nothing,
    /// Everything up to this offset.
    To(u64),
    /// Only this range; what lies before it stays.
    Data(u64, u64),
}

/// The refusal for consume mode when some entries would be skipped.
pub(crate) fn skipped_problems(entries: &[Entry]) -> Vec<Problem> {
    entries
        .iter()
        .filter_map(|e| e.skip.as_ref().map(|r| Problem { name: e.name.clone(), reason: r.clone() }))
        .collect()
}

pub(crate) fn whole(reason: &str) -> Problem {
    Problem { name: "(archief)".into(), reason: reason.into() }
}

pub(crate) const SOLID_REASON: &str = "solid archief of gecomprimeerde stream: bij een fout halverwege is de rest niet meer te redden (gebruik --allow-solid als je dat risico accepteert)";

pub(crate) struct Run<'a, P: FnMut(&Progress)> {
    pub(crate) entries: Vec<Entry>,
    pub(crate) report: Report,
    freer: Option<Freer>,
    allocated: u64,
    archive_path: &'a Path,
    archive_len: u64,
    total_bytes: u64,
    progress: P,
    overwrite: bool,
    live: Option<Arc<AtomicU64>>,
    /// End of the last released range, so ranges stay in order.
    last_end: u64,
    /// Whether the rest can be extracted after a failure halfway.
    rescuable: bool,
    /// Entries handled so far (7z offers them in block order, not index order).
    pub(crate) done: usize,
}

impl<'a, P: FnMut(&Progress)> Run<'a, P> {
    /// Opens the archive for freeing (consume mode) and creates the destination.
    /// The caller has already refused what consume mode cannot do.
    pub(crate) fn start(
        archive_path: &'a Path,
        dest: &Path,
        opts: &Options,
        entries: Vec<Entry>,
        progress: P,
        live: Option<Arc<AtomicU64>>,
        rescuable: bool,
    ) -> Result<Self, Error> {
        let archive_len = crate::source::total_len(archive_path).unwrap_or(0);
        let punch = if opts.consume { Some(open_for_punching(archive_path)?) } else { None };
        fs::create_dir_all(dest).map_err(|e| Error::Fatal(format!("kan doelmap niet maken: {e}").into()))?;
        let allocated = if opts.consume { crate::source::allocated(archive_path).unwrap_or(archive_len) } else { archive_len };
        let n = entries.len();
        Ok(Run {
            report: Report { entries: n, archive_len, peak: allocated, ..Default::default() },
            total_bytes: entries.iter().map(|e| e.size).sum(),
            entries,
            freer: punch.map(|f| Freer::new(f, archive_len, n)),
            allocated,
            archive_path,
            archive_len,
            progress,
            overwrite: opts.overwrite,
            live,
            last_end: 0,
            rescuable,
            done: 0,
        })
    }

    pub(crate) fn consume(&self) -> bool {
        self.freer.is_some()
    }

    fn set_live(&self) {
        if let Some(l) = &self.live {
            l.store(self.report.written, Ordering::Relaxed);
        }
    }

    /// Handles entry `i`. `data` reads its contents; `free` says afterwards what
    /// it releases; `mid`, for streams, says how far the input has been read.
    /// In consume mode any failure is returned (the caller aborts); otherwise
    /// it is recorded as a problem.
    pub(crate) fn entry(
        &mut self,
        i: usize,
        data: &mut dyn Read,
        free: &dyn Fn() -> Free,
        mid: Option<&dyn Fn() -> Free>,
    ) -> Result<(), (String, BoxErr)> {
        let (name, kind, skip, out_path) = {
            let e = &self.entries[i];
            (e.name.clone(), e.kind, e.skip.clone(), e.out_path.clone())
        };
        if self.entries[i].done {
            // Extracted by an earlier run; its part of the archive is freed.
            if let Some(fr) = self.freer.as_mut() {
                fr.push_data(name, self.last_end, self.last_end, None);
            }
            self.done += 1;
            (self.progress)(&Progress {
                done: self.done,
                total: self.entries.len(),
                name: &self.entries[i].name,
                written: self.report.written,
                total_bytes: self.total_bytes,
                archive_allocated: self.allocated,
            });
            return Ok(());
        }
        let mut out = None;
        if let Some(reason) = skip {
            self.report.problems.push(Problem { name: name.clone(), reason });
        } else {
            let path = out_path.expect("entries without a safe path are skipped");
            let result: Result<Option<File>, BoxErr> = match kind {
                Kind::Dir => fs::create_dir_all(&path).map(|_| None).map_err(Into::into),
                Kind::File => self.write_file(&name, data, &path, mid).map(Some),
            };
            match result {
                Ok(f) => {
                    if kind == Kind::Dir {
                        self.report.dirs += 1;
                    } else {
                        self.report.files += 1;
                    }
                    out = f;
                }
                Err(cause) if self.consume() => return Err((name, cause)),
                Err(cause) => self.report.problems.push(Problem { name: name.clone(), reason: cause.to_string() }),
            }
        }

        if let Some(fr) = self.freer.as_mut() {
            match free() {
                Free::Nothing => fr.push_data(name.clone(), self.last_end, self.last_end, out),
                Free::To(end) => {
                    self.last_end = self.last_end.max(end);
                    fr.push(name.clone(), self.last_end, out);
                }
                Free::Data(start, end) => {
                    let start = start.max(self.last_end);
                    self.last_end = self.last_end.max(end);
                    fr.push_data(name.clone(), start, self.last_end, out);
                }
            }
            self.allocated = crate::source::allocated(self.archive_path).unwrap_or(self.allocated);
            self.report.peak = self.report.peak.max(self.allocated + self.report.written);
            fr.advance(false)?;
            self.allocated = crate::source::allocated(self.archive_path).unwrap_or(self.allocated);
        } else {
            drop(out);
            self.report.peak = self.report.peak.max(self.allocated + self.report.written);
        }
        self.done += 1;
        (self.progress)(&Progress {
            done: self.done,
            total: self.entries.len(),
            name: &self.entries[i].name,
            written: self.report.written,
            total_bytes: self.total_bytes,
            archive_allocated: self.allocated,
        });
        Ok(())
    }

    fn write_file(&mut self, name: &str, data: &mut dyn Read, path: &Path, mid: Option<&dyn Fn() -> Free>) -> Result<File, BoxErr> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = if self.overwrite {
            File::create(path)?
        } else {
            OpenOptions::new().write(true).create_new(true).open(path)?
        };
        let before = self.report.written;
        let mut since_checkpoint = 0u64;
        let result = (|| -> Result<(), BoxErr> {
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = match data.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                };
                out.write_all(&buf[..n])?;
                self.report.written += n as u64;
                self.set_live();
                since_checkpoint += n as u64;
                if since_checkpoint >= checkpoint() {
                    since_checkpoint = 0;
                    if let (Some(mid), Some(fr)) = (mid, self.freer.as_mut()) {
                        // Free what the decoder has read, but only once this
                        // output so far and every earlier one are on disk.
                        out.sync_data()?;
                        fr.advance(true).map_err(|(_, e)| e)?;
                        self.allocated = crate::source::allocated(self.archive_path).unwrap_or(self.allocated);
                        self.report.peak = self.report.peak.max(self.allocated + self.report.written);
                        match mid() {
                            Free::To(end) => fr.punch_to(end)?,
                            Free::Data(start, end) => fr.punch_data(start, end)?,
                            Free::Nothing => {}
                        }
                        self.allocated = crate::source::allocated(self.archive_path).unwrap_or(self.allocated);
                    }
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(out),
            Err(e) => {
                drop(out);
                let _ = fs::remove_file(path);
                self.report.written = before;
                self.set_live();
                Err(format!("{name}: {e}").into())
            }
        }
    }

    /// Records a failure that stopped the whole archive (normal mode) or aborts (consume mode).
    pub(crate) fn stopped(mut self, name: String, cause: BoxErr) -> Result<Report, Error> {
        if let Some(fr) = self.freer.take() {
            let rescuable = self.rescuable;
            return Err(fr.abort_with(name, cause, self.report, rescuable));
        }
        self.report.problems.push(Problem { name, reason: format!("uitpakken gestopt: {cause}") });
        let missing = self.entries.len().saturating_sub(self.done);
        if missing > 0 {
            self.report.problems.push(Problem {
                name: "(archief)".into(),
                reason: format!("{missing} entr{} niet meer uitgepakt", if missing == 1 { "y" } else { "ies" }),
            });
        }
        Ok(self.report)
    }

    /// Finishes: in consume mode frees the rest and deletes the archive.
    /// `close` drops the format's open handles on the archive first.
    pub(crate) fn finish(mut self, close: impl FnOnce()) -> Result<Report, Error> {
        if self.done < self.entries.len() {
            let missing = self.entries.len() - self.done;
            let cause: BoxErr = format!("het archief eindigde na {} van {} entries", self.done, self.entries.len()).into();
            if self.freer.is_some() {
                close();
                return self.stopped("(archief)".into(), cause);
            }
            self.report.problems.push(Problem {
                name: "(archief)".into(),
                reason: format!("{missing} entr{} niet gevonden bij het uitpakken", if missing == 1 { "y" } else { "ies" }),
            });
        }
        let Some(mut fr) = self.freer.take() else {
            close();
            return Ok(self.report);
        };
        let rescuable = self.rescuable;
        if let Err((name, cause)) = fr.advance(true) {
            close();
            return Err(fr.abort_with(name, cause, self.report, rescuable));
        }
        if let Err(cause) = fr.punch_rest(self.archive_len) {
            close();
            return Err(fr.abort_with("(einde van het archief)".into(), cause, self.report, rescuable));
        }
        self.report.final_allocated = crate::source::allocated(self.archive_path).ok();
        fr.finish();
        close();
        if self.report.problems.is_empty() {
            crate::source::remove(self.archive_path).map_err(|e| Error::ConsumeAborted {
                entry: "(verwijderen)".into(),
                freed_up_to: self.archive_len,
                cause: format!("alles is uitgepakt, maar het lege archief kon niet worden verwijderd: {e}").into(),
                report: self.report.clone(),
                rescuable: true,
            })?;
            self.report.archive_deleted = true;
        }
        Ok(self.report)
    }
}

/// Counts the bytes read from the archive file, so a stream's position is known.
pub(crate) struct Tracked<R> {
    pub(crate) inner: R,
    pub(crate) pos: std::rc::Rc<std::cell::Cell<u64>>,
}

impl<R: Read> Read for Tracked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos.set(self.pos.get() + n as u64);
        Ok(n)
    }
}

impl<R: io::Seek> io::Seek for Tracked<R> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let p = self.inner.seek(to)?;
        self.pos.set(p);
        Ok(p)
    }
}
