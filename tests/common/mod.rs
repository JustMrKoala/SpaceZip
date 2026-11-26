#![allow(dead_code)]

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, ZipWriter};

/// A directory under the cargo target dir (NTFS on Windows) that is removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        // SPACEZIP_TEST_TMP overrides the compile-time path, for running
        // cross-compiled test binaries on another machine (e.g. Linux in WSL).
        let base = std::env::var_os("SPACEZIP_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
        let p = base.join(format!("{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Path of the spacezip binary; SPACEZIP_TEST_BIN overrides it (see TempDir::new).
pub fn bin() -> PathBuf {
    std::env::var_os("SPACEZIP_TEST_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spacezip")))
}

/// Deterministic incompressible bytes (xorshift), so compressed size is close to the real size.
pub fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Text that compresses well.
pub fn text_bytes(len: usize, seed: u64) -> Vec<u8> {
    let line = format!("regel {seed}: de kat zat op de mat en keek naar buiten\n");
    line.as_bytes().iter().copied().cycle().take(len).collect()
}

#[derive(Clone)]
pub enum Item {
    File {
        name: String,
        data: Vec<u8>,
        method: CompressionMethod,
        large: bool,
    },
    Dir(String),
    Encrypted(String, Vec<u8>),
    Symlink(String, String),
}

pub fn file(name: &str, data: Vec<u8>) -> Item {
    Item::File {
        name: name.into(),
        data,
        method: CompressionMethod::Deflated,
        large: false,
    }
}

pub fn stored(name: &str, data: Vec<u8>) -> Item {
    Item::File {
        name: name.into(),
        data,
        method: CompressionMethod::Stored,
        large: false,
    }
}

pub fn zip64(name: &str, data: Vec<u8>) -> Item {
    Item::File {
        name: name.into(),
        data,
        method: CompressionMethod::Deflated,
        large: true,
    }
}

fn write_items<W: Write + std::io::Seek>(w: &mut ZipWriter<W>, items: &[Item]) {
    for it in items {
        match it {
            Item::File {
                name,
                data,
                method,
                large,
            } => {
                let o = SimpleFileOptions::default()
                    .compression_method(*method)
                    .large_file(*large);
                w.start_file(name.as_str(), o).unwrap();
                w.write_all(data).unwrap();
            }
            Item::Dir(name) => {
                w.add_directory(name.as_str(), SimpleFileOptions::default())
                    .unwrap();
            }
            Item::Encrypted(name, data) => {
                let o = SimpleFileOptions::default().with_aes_encryption(AesMode::Aes256, "geheim");
                w.start_file(name.as_str(), o).unwrap();
                w.write_all(data).unwrap();
            }
            Item::Symlink(name, target) => {
                w.add_symlink(name.as_str(), target.as_str(), SimpleFileOptions::default())
                    .unwrap();
            }
        }
    }
}

/// Builds a zip in memory with a seekable writer (sizes in the local headers).
pub fn build_zip(items: &[Item]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    write_items(&mut w, items);
    w.finish().unwrap().into_inner()
}

/// Builds a zip with the streaming writer, which uses data descriptors.
pub fn build_zip_streaming(items: &[Item]) -> Vec<u8> {
    let mut w = ZipWriter::new_stream(Vec::new());
    write_items(&mut w, items);
    w.finish().unwrap().into_inner()
}

/// Replaces every occurrence of `from` with `to` (same length), e.g. to rename an
/// entry into something the writer would refuse to produce.
pub fn patch(bytes: &mut [u8], from: &[u8], to: &[u8]) -> usize {
    assert_eq!(from.len(), to.len());
    let mut count = 0;
    let mut i = 0;
    while i + from.len() <= bytes.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + from.len()].copy_from_slice(to);
            count += 1;
            i += from.len();
        } else {
            i += 1;
        }
    }
    count
}

/// Parsed fields of the local header at `offset`.
pub struct LocalHeader {
    pub flags: u16,
    pub compressed_size: u32,
    pub extra: Vec<u8>,
}

pub fn local_header(bytes: &[u8], offset: usize) -> LocalHeader {
    let h = &bytes[offset..];
    assert_eq!(&h[0..4], b"PK\x03\x04");
    let flags = u16::from_le_bytes([h[6], h[7]]);
    let compressed_size = u32::from_le_bytes([h[18], h[19], h[20], h[21]]);
    let name_len = u16::from_le_bytes([h[26], h[27]]) as usize;
    let extra_len = u16::from_le_bytes([h[28], h[29]]) as usize;
    LocalHeader {
        flags,
        compressed_size,
        extra: h[30 + name_len..30 + name_len + extra_len].to_vec(),
    }
}

/// True if an extra field block contains a field with this header id.
pub fn has_extra_field(extra: &[u8], id: u16) -> bool {
    let mut i = 0;
    while i + 4 <= extra.len() {
        let fid = u16::from_le_bytes([extra[i], extra[i + 1]]);
        let len = u16::from_le_bytes([extra[i + 2], extra[i + 3]]) as usize;
        if fid == id {
            return true;
        }
        i += 4 + len;
    }
    false
}

pub fn write_archive(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

/// Asserts that every file item ends up in `dest` with the same content.
pub fn assert_files_match(dest: &Path, items: &[Item]) {
    for it in items {
        if let Item::File { name, data, .. } = it {
            let got = fs::read(dest.join(name))
                .unwrap_or_else(|e| panic!("{name} ontbreekt in de uitvoer: {e}"));
            assert!(got == *data, "inhoud van {name} wijkt af");
        }
    }
}
