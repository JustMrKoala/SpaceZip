//! tar (plain and compressed), single compressed files and 7z. The archives
//! are made in the test with the same pure-Rust crates (writers).

mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use common::*;
use spacezip::{Compression, Error, Format, Options, Report, allocated_size, detect_format, extract};

const NORMAL: Options = Options { consume: false, overwrite: false, allow_solid: false };
const CONSUME: Options = Options { consume: true, overwrite: false, allow_solid: false };
const CONSUME_SOLID: Options = Options { consume: true, overwrite: false, allow_solid: true };

/// Frees in the middle of a big file every 1 MiB, so small test files show it.
fn init() {
    unsafe { std::env::set_var("SPACEZIP_TEST_CHECKPOINT", (1u64 << 20).to_string()) };
}

fn run(archive: &Path, dest: &Path, opts: &Options) -> Result<Report, Error> {
    init();
    extract(archive, dest, opts, |_| {})
}

/// (name, contents); a name ending in '/' is a directory.
type Item = (&'static str, Vec<u8>);

fn items() -> Vec<Item> {
    vec![
        ("map/", vec![]),
        ("map/ruis.bin", random_bytes(3 << 20, 1)),
        ("map/sub/tekst.txt", text_bytes(200_000, 2)),
        ("los.bin", random_bytes(2 << 20, 3)),
        ("leeg.txt", vec![]),
    ]
}

fn tar_bytes(items: &[Item]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    // As `tar -cf a.tar .` does: the folder itself first, as "./".
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Directory);
    h.set_size(0);
    h.set_mode(0o755);
    h.set_cksum();
    b.append_data(&mut h, "./", &[][..]).unwrap();
    for (name, data) in items {
        let mut h = tar::Header::new_gnu();
        if name.ends_with('/') {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_size(0);
            h.set_mode(0o755);
        } else {
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
        }
        h.set_cksum();
        b.append_data(&mut h, name, data.as_slice()).unwrap();
    }
    b.into_inner().unwrap()
}

fn compress(c: Compression, data: &[u8]) -> Vec<u8> {
    match c {
        Compression::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        Compression::Xz => {
            let mut w = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
            w.write_all(data).unwrap();
            w.finish().unwrap()
        }
        Compression::Bzip2 => {
            let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        Compression::Zstd => {
            #[cfg(feature = "zstd")]
            {
                zstd::encode_all(data, 1).unwrap()
            }
            #[cfg(not(feature = "zstd"))]
            unreachable!()
        }
    }
}

fn compressions() -> Vec<(Compression, &'static str)> {
    let mut v = vec![(Compression::Gzip, "gz"), (Compression::Xz, "xz"), (Compression::Bzip2, "bz2")];
    if cfg!(feature = "zstd") {
        v.push((Compression::Zstd, "zst"));
    }
    v
}

fn assert_items(dest: &Path, items: &[Item]) {
    for (name, data) in items {
        let p = dest.join(name.trim_end_matches('/'));
        if name.ends_with('/') {
            assert!(p.is_dir(), "{} ontbreekt", p.display());
        } else {
            assert_eq!(fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())), *data, "{name}");
        }
    }
}

fn write(t: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    write_archive(t.path(), name, bytes)
}

#[test]
fn formats_are_detected_by_content() {
    let t = TempDir::new("fmt-detect");
    let tar = tar_bytes(&items());
    assert_eq!(detect_format(&write(&t, "a.zip", &tar)).unwrap(), Format::Tar);
    for (c, ext) in compressions() {
        let p = write(&t, &format!("b.{ext}.zip"), &compress(c, &tar));
        assert_eq!(detect_format(&p).unwrap(), Format::Compressed(c));
    }
    let sz = sevenz(&t, "c.bin", &items(), false);
    assert_eq!(detect_format(&sz).unwrap(), Format::SevenZ);
}

#[test]
fn plain_tar_normal_and_consume() {
    let t = TempDir::new("tar-plain");
    let items = items();
    let bytes = tar_bytes(&items);
    let a = write(&t, "a.tar", &bytes);
    let r = run(&a, &t.path().join("normaal"), &NORMAL).unwrap();
    assert_items(&t.path().join("normaal"), &items);
    assert_eq!((r.files, r.dirs), (4, 2));
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert!(a.exists());

    let r = run(&a, &t.path().join("consume"), &CONSUME).unwrap();
    assert_items(&t.path().join("consume"), &items);
    assert!(r.archive_deleted && !a.exists());
    assert!(r.peak < r.naive_peak(), "piek {} niet onder A+B {}", r.peak, r.naive_peak());
}

#[test]
fn plain_tar_rescue_after_zeroed_start() {
    // What an aborted consume run leaves: the start zeroed, the rest intact.
    let t = TempDir::new("tar-rescue");
    let items = items();
    let mut bytes = tar_bytes(&items);
    // Zero everything up to the header of "los.bin" (the 4th entry).
    let pos = bytes.windows(7).position(|w| w == b"los.bin").unwrap();
    for b in &mut bytes[..pos] {
        *b = 0;
    }
    let a = write(&t, "a.tar", &bytes);
    // Elsewhere than the folder of the earlier run: refused.
    assert!(matches!(run(&a, &t.path().join("ergens"), &NORMAL), Err(Error::Fatal(_))));
    fs::create_dir(t.path().join("uit")).unwrap();
    let r = run(&a, &t.path().join("uit"), &NORMAL).unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_items(&t.path().join("uit"), &items[3..]);
}

#[test]
fn compressed_tar_normal_and_consume() {
    let t = TempDir::new("tar-compressed");
    let items = items();
    let tar = tar_bytes(&items);
    for (c, ext) in compressions() {
        let a = write(&t, &format!("a.tar.{ext}"), &compress(c, &tar));
        let dest = t.path().join(format!("normaal-{ext}"));
        let r = run(&a, &dest, &NORMAL).unwrap();
        assert_items(&dest, &items);
        assert!(r.problems.is_empty(), "{ext}: {:?}", r.problems);

        // A stream cannot be rescued halfway: consume needs --allow-solid.
        match run(&a, &t.path().join(format!("geweigerd-{ext}")), &CONSUME) {
            Err(Error::Refused(p)) => assert!(p.iter().any(|x| x.reason.contains("--allow-solid")), "{p:?}"),
            other => panic!("{ext}: verwacht weigering, kreeg {other:?}"),
        }
        assert!(!t.path().join(format!("geweigerd-{ext}")).exists());

        let dest = t.path().join(format!("consume-{ext}"));
        let r = run(&a, &dest, &CONSUME_SOLID).unwrap();
        assert_items(&dest, &items);
        assert!(r.archive_deleted && !a.exists(), "{ext}");
    }
}

#[test]
fn single_compressed_file_is_freed_while_written() {
    let t = TempDir::new("single");
    // Barely compressible, so the archive is about as big as the output.
    let data = random_bytes(12 << 20, 7);
    for (c, ext) in compressions() {
        let a = write(&t, &format!("schijf.img.{ext}"), &compress(c, &data));
        let dest = t.path().join(format!("uit-{ext}"));
        let r = run(&a, &dest, &NORMAL).unwrap();
        assert_eq!(fs::read(dest.join("schijf.img")).unwrap(), data, "{ext}");
        assert_eq!(r.files, 1);

        let dest = t.path().join(format!("consume-{ext}"));
        let archive_len = fs::metadata(&a).unwrap().len();
        assert!(allocated_size(&a).unwrap() >= archive_len / 2);
        let r = run(&a, &dest, &CONSUME_SOLID).unwrap();
        assert_eq!(fs::read(dest.join("schijf.img")).unwrap(), data, "{ext}");
        assert!(r.archive_deleted);
        // Without freeing during the file the peak would be about archive + output.
        assert!(
            r.peak < r.naive_peak() - archive_len / 3,
            "{ext}: piek {} niet duidelijk onder A+B {}",
            r.peak,
            r.naive_peak()
        );
    }
}

fn sevenz(t: &TempDir, name: &str, items: &[Item], solid: bool) -> PathBuf {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
    let path = t.path().join(name);
    let mut w = ArchiveWriter::create(&path).unwrap();
    if solid {
        let mut entries = Vec::new();
        let mut readers = Vec::new();
        for (n, d) in items {
            if n.ends_with('/') {
                w.push_archive_entry::<&[u8]>(ArchiveEntry::new_directory(n.trim_end_matches('/')), None).unwrap();
            } else if !d.is_empty() {
                entries.push(ArchiveEntry::new_file(n));
                readers.push(SourceReader::new(d.as_slice()));
            } else {
                w.push_archive_entry::<&[u8]>(ArchiveEntry::new_file(n), None).unwrap();
            }
        }
        w.push_archive_entries(entries, readers).unwrap();
    } else {
        for (n, d) in items {
            if n.ends_with('/') {
                w.push_archive_entry::<&[u8]>(ArchiveEntry::new_directory(n.trim_end_matches('/')), None).unwrap();
            } else {
                w.push_archive_entry(ArchiveEntry::new_file(n), Some(d.as_slice())).unwrap();
            }
        }
    }
    w.finish().unwrap();
    path
}

#[test]
fn sevenz_normal_and_consume() {
    let t = TempDir::new("7z");
    let items = items();
    for solid in [false, true] {
        let tag = if solid { "solid" } else { "los" };
        let a = sevenz(&t, &format!("{tag}.7z"), &items, solid);
        let dest = t.path().join(format!("normaal-{tag}"));
        let r = run(&a, &dest, &NORMAL).unwrap();
        assert_items(&dest, &items);
        assert!(r.problems.is_empty(), "{tag}: {:?}", r.problems);

        if solid {
            assert!(matches!(run(&a, &t.path().join("geweigerd"), &CONSUME), Err(Error::Refused(_))));
        }
        let opts = if solid { CONSUME_SOLID } else { CONSUME };
        let dest = t.path().join(format!("consume-{tag}"));
        let r = run(&a, &dest, &opts).unwrap();
        assert_items(&dest, &items);
        assert!(r.archive_deleted && !a.exists(), "{tag}");
        assert!(r.peak < r.naive_peak(), "{tag}: piek {} niet onder A+B {}", r.peak, r.naive_peak());
    }
}

#[test]
fn tar_skips_links_and_unsafe_paths() {
    let t = TempDir::new("tar-links");
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_size(0);
    h.set_cksum();
    b.append_link(&mut h, "link", "/etc/passwd").unwrap();
    let mut h = tar::Header::new_old();
    h.set_size(3);
    // Written straight into the header, since the builder refuses "..".
    h.as_old_mut().name[..9].copy_from_slice(b"../uit.tx");
    h.set_cksum();
    b.append(&h, &b"abc"[..]).unwrap();
    let mut h = tar::Header::new_gnu();
    h.set_size(2);
    h.set_cksum();
    b.append_data(&mut h, "goed.txt", &b"ok"[..]).unwrap();
    let a = write(&t, "a.tar", &b.into_inner().unwrap());
    let r = run(&a, &t.path().join("uit"), &NORMAL).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
    assert!(!t.path().join("uit.tx").exists());
    assert!(matches!(run(&a, &t.path().join("c"), &CONSUME), Err(Error::Refused(_))));
}

#[test]
fn sevenz_rescue_after_freed_blocks() {
    // What an aborted consume run on a non-solid 7z leaves: the first files are
    // out, their blocks hold zeros, the rest and both headers are intact.
    let t = TempDir::new("7z-rescue");
    let items = items();
    let a = sevenz(&t, "a.7z", &items, false);
    let dest = t.path().join("uit");
    run(&a, &dest, &NORMAL).unwrap();
    // Take the last file away again and zero the packed data of the others.
    fs::remove_file(dest.join("los.bin")).unwrap();
    let archive = sevenz_rust2::Archive::open(&a).unwrap();
    let start = 32 + archive.pack_pos();
    let los = archive.files.iter().position(|f| f.name == "los.bin").unwrap();
    let block = archive.stream_map.file_block_index[los].unwrap();
    let first = archive.stream_map.block_first_pack_stream_index()[block];
    let los_start = start + archive.stream_map.pack_stream_offsets()[first];
    let mut bytes = fs::read(&a).unwrap();
    for b in &mut bytes[start as usize..los_start as usize] {
        *b = 0;
    }
    fs::write(&a, &bytes).unwrap();
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 1, "{:?}", r.problems);
    assert_items(&dest, &items);
}

/// Cuts `bytes` into parts of `size` as `name.001`, `name.002`, ...
fn split(t: &TempDir, name: &str, bytes: &[u8], size: usize) -> PathBuf {
    for (i, chunk) in bytes.chunks(size).enumerate() {
        fs::write(t.path().join(format!("{name}.{:03}", i + 1)), chunk).unwrap();
    }
    t.path().join(format!("{name}.001"))
}

fn parts_left(t: &TempDir, name: &str) -> usize {
    (1..100).filter(|i| t.path().join(format!("{name}.{i:03}")).exists()).count()
}

#[test]
fn split_sets_normal_and_consume() {
    let t = TempDir::new("split");
    let items = items();
    let zip_items: Vec<common::Item> = items
        .iter()
        .filter(|(n, _)| !n.ends_with('/'))
        .map(|(n, d)| common::stored(n, d.clone()))
        .collect();
    let seven = fs::read(sevenz(&t, "bron.7z", &items, false)).unwrap();
    let sets: Vec<(&str, Vec<u8>, Options)> = vec![
        ("a.tar", tar_bytes(&items), CONSUME),
        ("a.tar.gz", compress(Compression::Gzip, &tar_bytes(&items)), CONSUME_SOLID),
        ("a.7z", seven, CONSUME),
        ("a.zip", build_zip(&zip_items), CONSUME),
    ];
    for (name, bytes, opts) in sets {
        let first = split(&t, name, &bytes, 700_000);
        assert!(parts_left(&t, name) >= 4, "{name}");
        let dest = t.path().join(format!("normaal-{name}"));
        let r = run(&first, &dest, &NORMAL).unwrap();
        assert!(r.problems.is_empty(), "{name}: {:?}", r.problems);
        assert_eq!(r.archive_len, bytes.len() as u64, "{name}");
        assert_eq!(fs::read(dest.join("los.bin")).unwrap(), items[3].1, "{name}");

        let dest = t.path().join(format!("consume-{name}"));
        let r = run(&first, &dest, &opts).unwrap();
        assert_eq!(fs::read(dest.join("map/ruis.bin")).unwrap(), items[1].1, "{name}");
        assert_eq!(fs::read(dest.join("los.bin")).unwrap(), items[3].1, "{name}");
        assert!(r.archive_deleted, "{name}");
        assert_eq!(parts_left(&t, name), 0, "{name}: delen blijven over");
        assert!(r.peak < r.naive_peak(), "{name}: piek {} niet onder A+B {}", r.peak, r.naive_peak());
    }
}

fn crash_after(archive: &Path, dest: &Path, opts: &Options, after: usize) {
    init();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = extract(archive, dest, opts, |p| {
            if p.done == after {
                panic!("gesimuleerde crash");
            }
        });
    }));
    assert!(r.is_err(), "de run had moeten crashen");
}

fn many() -> Vec<Item> {
    const NAMES: [&str; 8] = ["d0.bin", "d1.bin", "d2.bin", "d3.bin", "m/d4.bin", "m/d5.bin", "m/d6.bin", "m/d7.bin"];
    NAMES.iter().enumerate().map(|(i, n)| (*n, random_bytes(2 << 20, 60 + i as u64))).collect()
}

#[test]
fn tar_and_7z_resume_after_a_crash() {
    let t = TempDir::new("resume-fmt");
    let items = many();
    let seven = sevenz(&t, "bron.7z", &items, false);
    for (name, bytes) in [("a.tar", tar_bytes(&items)), ("a.7z", fs::read(&seven).unwrap())] {
        let a = write(&t, name, &bytes);
        let dest = t.path().join(format!("uit-{name}"));
        crash_after(&a, &dest, &CONSUME, 6);
        assert!(allocated_size(&a).unwrap() < fs::metadata(&a).unwrap().len(), "{name}: niets vrijgegeven");
        fs::write(dest.join("m/d6.bin"), b"half").unwrap();

        let r = run(&a, &dest, &CONSUME).unwrap();
        assert!(r.problems.is_empty(), "{name}: {:?}", r.problems);
        assert!(r.archive_deleted, "{name}");
        assert_items(&dest, &items);
    }
}
