//! 7z, decoded by the pure-Rust `sevenz-rust2` crate.
//!
//! A 7z archive starts with a 32 byte signature header that points at the
//! real header at the end. In between lie the packed streams, one run per
//! block (a block is one compressed unit: in a solid archive many files, in a
//! non-solid one a single file). The crate decodes the blocks in order and
//! reads each block's packed data front to back.
//!
//! So after each file the archive can be freed from the start of its block up
//! to where the decoder has read, capped at the end of the block, also in the
//! middle of a big file (see [`crate::seq`]). The signature header and the
//! header at the end stay until everything is out.
//!
//! A block is one stream: after a failure in the middle of a block the rest
//! of that block is lost. Consume mode therefore needs `--allow-solid` for an
//! archive where a block holds more than one file, and a failure is reported
//! as not rescuable.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use sevenz_rust2::{ArchiveEntry, ArchiveReader, EntryDecision, Password};

use crate::rar::safe_relative;
use crate::seq::{Free, Run, SOLID_REASON, Tracked, skipped_problems, whole};
use crate::{BoxErr, Entry, Error, Kind, Options, Progress, Report, check_done, has_holes, preflight, range_is_zero};

/// Size of the signature header in front of the packed streams.
const SIGNATURE_HEADER: u64 = 32;

fn is_link(e: &ArchiveEntry) -> bool {
    let a = e.windows_attributes;
    let reparse = e.has_windows_attributes && a & 0x400 != 0;
    // p7zip stores the Unix mode in the high 16 bits, flagged by 0x8000.
    let unix_link = e.has_windows_attributes && a & 0x8000 != 0 && ((a >> 16) & 0o170000) == 0o120000;
    reparse || unix_link
}

pub(crate) fn extract(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    progress: impl FnMut(&Progress),
    live: Option<Arc<AtomicU64>>,
) -> Result<Report, Error> {
    let pos = Rc::new(Cell::new(0));
    let file = crate::source::Concat::open(archive_path).map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let mut reader = ArchiveReader::new(Tracked { inner: file, pos: pos.clone() }, Password::empty()).map_err(|e| {
        Error::Fatal(format!("kan 7z-archief niet lezen: {e} (versleutelde bestandsnamen worden niet ondersteund)").into())
    })?;
    // Decode on this thread, so the read position is ours to follow.
    reader.set_thread_count(1);

    let archive = reader.archive();
    let files: Vec<ArchiveEntry> = archive.files.clone();
    let file_block: Vec<Option<usize>> = archive.stream_map.file_block_index.clone();
    let encrypted: Vec<bool> = (0..files.len()).map(|i| archive.is_file_encrypted(i)).collect();
    let base = archive.files.as_ptr() as usize;

    // Where each block's packed data lies in the file.
    let pack_start = SIGNATURE_HEADER + archive.pack_pos();
    let offsets = archive.stream_map.pack_stream_offsets();
    let first = archive.stream_map.block_first_pack_stream_index();
    let pack_end = pack_start + archive.pack_sizes().iter().sum::<u64>();
    let blocks: Vec<(u64, u64)> = (0..archive.blocks.len())
        .map(|b| {
            let s = offsets.get(*first.get(b).unwrap_or(&usize::MAX)).map(|o| pack_start + o).unwrap_or(pack_end);
            let e = first.get(b + 1).and_then(|i| offsets.get(*i)).map(|o| pack_start + o).unwrap_or(pack_end);
            (s, e)
        })
        .collect();
    let mut per_block = vec![0usize; blocks.len()];
    for (i, b) in file_block.iter().enumerate() {
        if let Some(b) = b {
            if files[i].has_stream {
                per_block[*b] += 1;
            }
        }
    }
    let solid = per_block.iter().any(|&n| n > 1);

    let mut entries: Vec<Entry> = files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let name = f.name.clone();
            let out_path = safe_relative(&name).map(|rel| dest.join(rel));
            let kind = if f.is_directory { Kind::Dir } else { Kind::File };
            let skip = if out_path.is_none() {
                Some("onveilig pad (absoluut of buiten de doelmap), overgeslagen".to_string())
            } else if encrypted[i] {
                Some("versleuteld, wachtwoorden worden niet ondersteund, overgeslagen".to_string())
            } else if f.is_anti_item {
                Some("verwijder-markering (anti-item), overgeslagen".to_string())
            } else if is_link(f) {
                Some("symbolische link of verwijzing, overgeslagen".to_string())
            } else {
                None
            };
            Entry {
                index: i,
                header_start: 0,
                compressed_size: f.compressed_size,
                size: if kind == Kind::File && skip.is_none() { f.size } else { 0 },
                kind,
                name,
                out_path,
                skip,
                done: false,
            }
        })
        .collect();
    // After an interrupted consume run (see the zip side): a block whose
    // packed data is already freed was safely extracted. Only looked for when
    // the archive has holes; a solid block cannot be continued anyway.
    let mut resume = false;
    if !solid && has_holes(archive_path) {
        for (b, &(s, e)) in blocks.iter().enumerate() {
            if range_is_zero(archive_path, s, e).unwrap_or(false) {
                for (i, fb) in file_block.iter().enumerate() {
                    if *fb == Some(b) {
                        entries[i].done = true;
                        resume = true;
                    }
                }
            }
        }
    }
    let opts = &Options { overwrite: opts.overwrite || resume, ..opts.clone() };
    preflight(&mut entries, opts.overwrite);
    let mut early_problems = Vec::new();
    let resumed = check_done(&mut entries, &mut early_problems)?;

    if opts.consume {
        let mut refused = skipped_problems(&entries);
        if solid && !opts.allow_solid {
            refused.push(whole(SOLID_REASON));
        }
        let ordered = blocks.windows(2).all(|w| w[0].1 <= w[1].0) && blocks.iter().all(|(s, e)| s <= e);
        if !ordered || pack_end > crate::source::total_len(archive_path).unwrap_or(0) {
            refused.push(whole("onverwachte indeling van de blokken in het archief"));
        }
        if !refused.is_empty() {
            return Err(Error::Refused(refused));
        }
    }

    let mut skipped_block = vec![true; blocks.len()];
    for (i, b) in file_block.iter().enumerate() {
        if let Some(b) = b {
            if files[i].has_stream && entries[i].skip.is_none() && !entries[i].done {
                skipped_block[*b] = false;
            }
        }
    }

    let n = entries.len();
    let mut run = Run::start(archive_path, dest, opts, entries, progress, live, !solid)?;
    run.report.problems.extend(early_problems);
    run.report.resumed = resumed;
    let mut handled = vec![false; n];
    let mut failed: Option<(String, BoxErr)> = None;

    let result = reader.for_each_entries_with_decision(|entry, data| {
        let addr = entry as *const ArchiveEntry as usize;
        let size = std::mem::size_of::<ArchiveEntry>().max(1);
        let i = match addr.checked_sub(base).map(|d| d / size).filter(|&i| i < n) {
            Some(i) if std::ptr::eq(entry, &files[i]) || files[i].name == entry.name => i,
            _ => match files.iter().position(|f| f.name == entry.name) {
                Some(i) => i,
                None => {
                    failed = Some((entry.name.clone(), "onbekende entry in het archief".into()));
                    return Err(sevenz_rust2::Error::Other("onbekende entry".into()));
                }
            },
        };
        if handled[i] {
            return Ok(EntryDecision::Continue);
        }
        handled[i] = true;
        // A block whose files are all skipped is not decoded at all. That covers
        // an encrypted block, and a rescue run after an aborted consume: the
        // freed blocks hold zeros, but their files are already in the folder.
        let block_skipped = file_block[i].is_some_and(|b| skipped_block[b]);
        if encrypted[i] || block_skipped {
            // Its other entries are recorded afterwards.
            let empty: &mut dyn std::io::Read = &mut [0u8; 0].as_slice();
            let r = run.entry(i, empty, &|| Free::Nothing, None);
            if let Err(e) = r {
                failed = Some(e);
                return Err(sevenz_rust2::Error::Other("gestopt".into()));
            }
            return Ok(EntryDecision::SkipBlock);
        }
        let block = file_block[i].filter(|_| files[i].has_stream).map(|b| blocks[b]);
        let p = pos.clone();
        let free = move || match block {
            Some((s, e)) => Free::Data(s, p.get().clamp(s, e)),
            None => Free::Nothing,
        };
        let r = run.entry(i, data, &free, Some(&free));
        match r {
            Ok(()) => Ok(EntryDecision::Continue),
            Err(e) => {
                failed = Some(e);
                Err(sevenz_rust2::Error::Other("gestopt".into()))
            }
        }
    });

    if let Err(e) = result {
        let (name, cause) = failed.take().unwrap_or_else(|| ("(archief)".into(), Box::new(e) as BoxErr));
        if run.consume() {
            drop(reader);
            return run.stopped(name, cause);
        }
        // Normal mode: a damaged block stops the crate; report it and what was left.
        run.report.problems.push(crate::Problem { name, reason: cause.to_string() });
    }
    // Entries the crate never offered (skipped blocks) are recorded with their reason.
    for i in 0..n {
        if !handled[i] {
            let empty: &mut dyn std::io::Read = &mut [0u8; 0].as_slice();
            if run.entries[i].skip.is_none() && !run.entries[i].done {
                run.entries[i].skip = Some("niet uitgepakt: het blok kon niet worden gelezen".into());
            }
            if let Err((name, cause)) = run.entry(i, empty, &|| Free::Nothing, None) {
                drop(reader);
                return run.stopped(name, cause);
            }
        }
    }
    run.finish(move || drop(reader))
}
