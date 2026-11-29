//! An archive on disk: one file, or a split set (`name.001`, `name.002`, ...)
//! as made by 7-Zip, `split` and many download tools. A split set is simply
//! the archive cut into pieces, so it is read as one continuous file.
//!
//! In consume mode a part is deleted as soon as everything in it is freed,
//! so a set of many parts shrinks part by part.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::BoxErr;

/// The parts of the archive that starts at `path`, in order. A file whose
/// name ends in `.001` (and that has a `.002` next to it) starts a split set;
/// anything else is a single part.
pub fn parts(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(stem) = name.strip_suffix(".001") else { return vec![path.to_path_buf()] };
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    // Consume mode deletes parts from the front, so what is left is a run
    // that may start later than .001.
    let mut out = Vec::new();
    for i in 1..1000 {
        let p = dir.join(format!("{stem}.{i:03}"));
        if p.is_file() {
            out.push(p);
        } else if !out.is_empty() {
            break;
        }
    }
    if out.is_empty() {
        out.push(path.to_path_buf());
    }
    out
}

/// Total length of all parts.
pub fn total_len(path: &Path) -> io::Result<u64> {
    let mut sum = 0;
    for p in parts(path) {
        sum += fs::metadata(p)?.len();
    }
    Ok(sum)
}

/// Bytes the parts still occupy on disk (deleted parts count as zero).
pub fn allocated(path: &Path) -> io::Result<u64> {
    let mut sum = 0;
    for p in parts(path) {
        match crate::allocated_size(&p) {
            Ok(n) => sum += n,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(sum)
}

/// Deletes every part that is still there.
pub fn remove(path: &Path) -> io::Result<()> {
    for p in parts(path) {
        match fs::remove_file(&p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// All parts read as one file.
pub struct Concat {
    parts: Vec<(File, u64, u64)>,
    pos: u64,
    total: u64,
    /// Part whose file position is known to equal `pos`.
    synced: Option<usize>,
}

impl Concat {
    pub fn open(path: &Path) -> io::Result<Concat> {
        let mut parts = Vec::new();
        let mut start = 0;
        for p in parts_list(path) {
            let f = File::open(&p)?;
            let len = f.metadata()?.len();
            parts.push((f, start, len));
            start += len;
        }
        Ok(Concat { parts, pos: 0, total: start, synced: None })
    }
}

fn parts_list(path: &Path) -> Vec<PathBuf> {
    parts(path)
}

impl Read for Concat {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total {
            return Ok(0);
        }
        let i = self.parts.iter().position(|(_, s, l)| self.pos < s + l).expect("pos < total");
        let (f, s, l) = &mut self.parts[i];
        if self.synced != Some(i) {
            f.seek(SeekFrom::Start(self.pos - *s))?;
        }
        let room = (*s + *l - self.pos).min(buf.len() as u64) as usize;
        let n = f.read(&mut buf[..room])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "deel van het archief is korter geworden"));
        }
        self.pos += n as u64;
        // At the end of a part the next read starts in the next file.
        self.synced = if self.pos < *s + *l { Some(i) } else { None };
        Ok(n)
    }
}

impl Seek for Concat {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.total as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek voor het begin"));
        }
        if new as u64 != self.pos {
            self.synced = None;
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Where the archive is freed: one file, or the parts of a set.
pub(crate) struct Target {
    parts: Vec<Part>,
    /// Everything below this offset is freed (contiguous mode).
    covered: u64,
}

struct Part {
    file: Option<File>,
    path: PathBuf,
    start: u64,
    len: u64,
}

impl Target {
    pub(crate) fn single(file: File, path: &Path) -> io::Result<Target> {
        let len = file.metadata()?.len();
        Ok(Target { parts: vec![Part { file: Some(file), path: path.to_path_buf(), start: 0, len }], covered: 0 })
    }

    pub(crate) fn add(&mut self, file: File, path: &Path) -> io::Result<()> {
        let start = self.parts.last().map(|p| p.start + p.len).unwrap_or(0);
        let len = file.metadata()?.len();
        self.parts.push(Part { file: Some(file), path: path.to_path_buf(), start, len });
        Ok(())
    }

    /// Frees `start..end` (offsets in the whole set). A part that is freed
    /// from its first to its last byte is deleted.
    pub(crate) fn punch(&mut self, start: u64, end: u64) -> Result<(), BoxErr> {
        for p in &self.parts {
            let (s, e) = (start.max(p.start), end.min(p.start + p.len));
            if s < e {
                if let Some(f) = &p.file {
                    crate::punch_range(f, s - p.start, e - p.start)?;
                }
            }
        }
        if start <= self.covered {
            self.covered = self.covered.max(end);
        }
        // Never the last part: some formats keep their directory at the very end.
        let last = self.parts.len().saturating_sub(1);
        for p in &mut self.parts[..last] {
            if p.file.is_some() && p.start + p.len <= self.covered {
                p.file = None;
                fs::remove_file(&p.path)?;
            }
        }
        Ok(())
    }
}
