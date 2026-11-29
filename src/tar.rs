//! tar, plain or compressed (gzip, xz, zstd, bzip2), and single compressed
//! files such as `disk.img.xz`.
//!
//! A plain tar is a row of 512 byte headers, each followed by its data. Once
//! entry i is on disk, everything up to the end of its data can go, and what
//! follows is still a valid tar from the next header on. A later run reads past
//! the zeroed start (zero blocks are skipped), so after a failure halfway the
//! rest can be rescued by extracting again into the same folder.
//!
//! A compressed tar is one stream. The decoder never looks back, so whatever
//! it has read can be freed, also in the middle of one big file (see
//! [`crate::seq`]). But a stream cannot be restarted in the middle: after a
//! failure the rest is lost. So consume mode needs `--allow-solid` there, as
//! with a solid RAR.
//!
//! The entries are listed in a first pass (cheap for a plain tar, a full
//! decode for a compressed one), so the preflight sees all names before
//! anything is written, exactly as for zip and RAR.

use std::cell::Cell;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::rar::safe_relative;
use crate::source::Concat;
use crate::seq::{Free, Run, SOLID_REASON, Tracked, skipped_problems, whole};
use crate::{BoxErr, Entry, Error, Kind, Options, Progress, Report, preflight};

/// Compression around a tar or a single file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Gzip,
    Xz,
    Zstd,
    Bzip2,
}

impl Compression {
    /// By the magic bytes at the start of the file.
    pub fn sniff(head: &[u8]) -> Option<Compression> {
        if head.starts_with(&[0x1f, 0x8b]) {
            Some(Compression::Gzip)
        } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
            Some(Compression::Xz)
        } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Some(Compression::Zstd)
        } else if head.len() >= 4 && head.starts_with(b"BZh") && (b'1'..=b'9').contains(&head[3]) {
            Some(Compression::Bzip2)
        } else {
            None
        }
    }

    /// File name extensions that mean this compression (lower case).
    fn extensions(self) -> &'static [&'static str] {
        match self {
            Compression::Gzip => &["gz", "gzip"],
            Compression::Xz => &["xz"],
            Compression::Zstd => &["zst", "zstd"],
            Compression::Bzip2 => &["bz2", "bzip2"],
        }
    }
}

/// Whether a 512 byte block is a tar header: "ustar" magic, or a valid checksum.
pub fn looks_like_tar(block: &[u8]) -> bool {
    if block.len() < 512 || block.iter().all(|&b| b == 0) {
        return false;
    }
    if &block[257..262] == b"ustar" {
        return true;
    }
    // Old (v7) tar: the checksum counts the header with its own field as spaces.
    let field = &block[148..156];
    let text: String = field.iter().take_while(|&&b| b != 0 && b != b' ').map(|&b| b as char).collect();
    let Ok(stored) = u32::from_str_radix(text.trim(), 8) else { return false };
    let sum: u32 = block.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u32 }).sum();
    sum == stored
}

fn decoder<'r>(c: Compression, r: impl Read + 'r) -> io::Result<Box<dyn Read + 'r>> {
    Ok(match c {
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Compression::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        #[cfg(feature = "zstd")]
        Compression::Zstd => Box::new(zstd::stream::read::Decoder::new(r)?),
        #[cfg(not(feature = "zstd"))]
        Compression::Zstd => {
            return Err(io::Error::other("zstd is niet ingebouwd in deze versie van spacezip"));
        }
    })
}

/// The archive as a stream of tar (or file) bytes, plus how far the file has been read.
fn open_stream(path: &Path, c: Option<Compression>) -> io::Result<(Box<dyn Read>, Rc<Cell<u64>>)> {
    let pos = Rc::new(Cell::new(0));
    let file = Tracked { inner: Concat::open(path)?, pos: pos.clone() };
    let buffered = BufReader::with_capacity(256 * 1024, file);
    let stream: Box<dyn Read> = match c {
        None => Box::new(buffered),
        Some(c) => decoder(c, buffered)?,
    };
    Ok((stream, pos))
}

/// What a compressed file holds.
enum Inner {
    Tar,
    /// One file, with the name to give it.
    Single(String),
}

fn inner_kind(path: &Path, c: Compression) -> Result<Inner, Error> {
    let (mut s, _) = open_stream(path, Some(c)).map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let mut head = vec![0u8; 512];
    let mut n = 0;
    while n < head.len() {
        match s.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::Fatal(format!("kan archief niet uitpakken: {e}").into())),
        }
    }
    if n == 512 && looks_like_tar(&head) {
        return Ok(Inner::Tar);
    }
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = file_name.to_lowercase();
    let stem = c
        .extensions()
        .iter()
        .find_map(|ext| {
            lower
                .strip_suffix(&format!(".{ext}"))
                .map(|s| file_name[..s.len()].to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{file_name}.uit"));
    Ok(Inner::Single(stem))
}

/// Entry types that stand for something in the archive (metadata headers do not).
fn listed(t: tar::EntryType) -> bool {
    !matches!(t, tar::EntryType::XGlobalHeader | tar::EntryType::XHeader | tar::EntryType::GNULongName | tar::EntryType::GNULongLink)
}

fn skip_reason(t: tar::EntryType) -> Option<&'static str> {
    use tar::EntryType as T;
    match t {
        T::Regular | T::Continuous | T::Directory => None,
        T::Symlink | T::Link => Some("symbolische of harde link, overgeslagen"),
        T::GNUSparse => Some("sparse bestand in de tar, wordt niet ondersteund, overgeslagen"),
        _ => Some("speciaal bestand (apparaat of pipe), overgeslagen"),
    }
}

fn name_of<R: Read>(e: &tar::Entry<'_, R>) -> String {
    String::from_utf8_lossy(&e.path_bytes()).into_owned()
}

fn make_entry(i: usize, name: String, t: tar::EntryType, size: u64, dest: &Path) -> Entry {
    // `tar -czf a.tgz .` stores the folder itself as "./": that is the destination.
    let is_root = t == tar::EntryType::Directory && name.split(['/', '\\']).all(|p| p.is_empty() || p == ".");
    let out_path = if is_root { Some(dest.to_path_buf()) } else { safe_relative(&name).map(|rel| dest.join(rel)) };
    let kind = if t == tar::EntryType::Directory { Kind::Dir } else { Kind::File };
    let skip = if out_path.is_none() {
        Some("onveilig pad (absoluut of buiten de doelmap), overgeslagen".to_string())
    } else {
        skip_reason(t).map(str::to_string)
    };
    Entry {
        index: i,
        header_start: 0,
        compressed_size: 0,
        size: if kind == Kind::File && skip.is_none() { size } else { 0 },
        kind,
        name,
        out_path,
        skip,
        done: false,
    }
}

fn list(path: &Path, c: Option<Compression>, dest: &Path) -> Result<Vec<Entry>, BoxErr> {
    let mut out = Vec::new();
    if c.is_none() {
        // Plain tar: headers only, the data is skipped by seeking.
        let mut ar = tar::Archive::new(Concat::open(path)?);
        ar.set_ignore_zeros(true);
        for item in ar.entries_with_seek()? {
            let e = item?;
            let t = e.header().entry_type();
            if listed(t) {
                out.push(make_entry(out.len(), name_of(&e), t, e.size(), dest));
            }
        }
    } else {
        let (s, _) = open_stream(path, c)?;
        let mut ar = tar::Archive::new(s);
        for item in ar.entries()? {
            let e = item?;
            let t = e.header().entry_type();
            if listed(t) {
                out.push(make_entry(out.len(), name_of(&e), t, e.size(), dest));
            }
        }
    }
    Ok(out)
}

pub(crate) fn extract(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    progress: impl FnMut(&Progress),
    live: Option<Arc<AtomicU64>>,
    compression: Option<Compression>,
) -> Result<Report, Error> {
    let inner = match compression {
        None => Inner::Tar,
        Some(c) => inner_kind(archive_path, c)?,
    };
    if let Inner::Single(name) = inner {
        return extract_single(archive_path, dest, opts, progress, live, compression.unwrap(), name);
    }

    let mut entries = list(archive_path, compression, dest)
        .map_err(|e| Error::Fatal(format!("kan tar-archief niet lezen: {e}").into()))?;
    // After an interrupted consume run the start of a plain tar is freed. The
    // listing skips those zeros, so it holds only what is still to do; a half
    // written file from that run may be overwritten.
    let resume = compression.is_none() && crate::freed_prefix(archive_path).unwrap_or(0) > 0;
    if resume && !dest.is_dir() {
        return Err(Error::Fatal(
            "dit archief is al deels uitgepakt door een eerdere run die halverwege stopte; geef dezelfde doelmap op om verder te gaan"
                .into(),
        ));
    }
    let opts = &Options { overwrite: opts.overwrite || resume, ..opts.clone() };
    preflight(&mut entries, opts.overwrite);
    let rescuable = compression.is_none();
    if opts.consume {
        let mut refused = skipped_problems(&entries);
        if !rescuable && !opts.allow_solid {
            refused.push(whole(SOLID_REASON));
        }
        if !refused.is_empty() {
            return Err(Error::Refused(refused));
        }
    }

    let mut run = Run::start(archive_path, dest, opts, entries, progress, live, rescuable)?;
    let (stream, pos) = open_stream(archive_path, compression)
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let mut ar = tar::Archive::new(stream);
    ar.set_ignore_zeros(compression.is_none());
    let iter = match ar.entries() {
        Ok(it) => it,
        Err(e) => return run.stopped("(archief)".into(), e.into()),
    };
    let mut i = 0;
    for item in iter {
        let mut e = match item {
            Ok(e) => e,
            Err(err) => {
                let name = run.entries.get(i).map(|x| x.name.clone()).unwrap_or_default();
                return run.stopped(name, err.into());
            }
        };
        let t = e.header().entry_type();
        if !listed(t) {
            continue;
        }
        if i >= run.entries.len() || name_of(&e) != run.entries[i].name {
            return run.stopped(name_of(&e), "het archief veranderde tussen lezen en uitpakken".into());
        }
        let data_end = e.raw_file_position() + e.size();
        let p = pos.clone();
        let free = move || if rescuable { Free::To(data_end) } else { Free::To(p.get()) };
        let p = pos.clone();
        let mid = move || Free::To(p.get());
        let mid_ref: Option<&dyn Fn() -> Free> = if rescuable { None } else { Some(&mid) };
        if let Err((name, cause)) = run.entry(i, &mut e, &free, mid_ref) {
            return run.stopped(name, cause);
        }
        i += 1;
    }
    run.finish(move || drop(ar))
}

fn extract_single(
    archive_path: &Path,
    dest: &Path,
    opts: &Options,
    progress: impl FnMut(&Progress),
    live: Option<Arc<AtomicU64>>,
    c: Compression,
    name: String,
) -> Result<Report, Error> {
    let mut entries = vec![make_entry(0, name, tar::EntryType::Regular, 0, dest)];
    preflight(&mut entries, opts.overwrite);
    if opts.consume {
        let mut refused = skipped_problems(&entries);
        if !opts.allow_solid {
            refused.push(whole(SOLID_REASON));
        }
        if !refused.is_empty() {
            return Err(Error::Refused(refused));
        }
    }
    let mut run = Run::start(archive_path, dest, opts, entries, progress, live, false)?;
    let (mut stream, pos) = open_stream(archive_path, Some(c))
        .map_err(|e| Error::Fatal(format!("kan archief niet openen: {e}").into()))?;
    let p = pos.clone();
    let free = move || Free::To(p.get());
    let p = pos.clone();
    let mid = move || Free::To(p.get());
    if let Err((name, cause)) = run.entry(0, &mut stream, &free, Some(&mid)) {
        return run.stopped(name, cause);
    }
    run.finish(move || drop(stream))
}
