//! RAR tests. Archives are generated with the rars writer (RAR 2.9 format, that
//! is RAR4, and RAR5; solid and not), plus a few small fixtures made with real
//! WinRAR 7 in tests/fixtures/rar (see make.ps1 there).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::*;
use rars::version::ArchiveVersion;
use spacezip::{Error, Format, Options, Report, allocated_size, detect_format, extract};

const NORMAL: Options = Options {
    consume: false,
    overwrite: false,
    allow_solid: false,
};
const CONSUME: Options = Options {
    consume: true,
    overwrite: false,
    allow_solid: false,
};
const CONSUME_SOLID: Options = Options {
    consume: true,
    overwrite: false,
    allow_solid: true,
};

fn run(archive: &Path, dest: &Path, opts: &Options) -> Result<Report, Error> {
    extract(archive, dest, opts, |_| {})
}

#[derive(Clone)]
enum R {
    File(&'static str, Vec<u8>),
    Dir(&'static str),
    Encrypted(&'static str, Vec<u8>),
    Symlink(&'static str, &'static str),
}

fn build(version: ArchiveVersion, solid: bool, store: bool, items: &[R]) -> Vec<u8> {
    let mut b = rars::Builder::new(version).solid(solid).store(store);
    for it in items {
        match it {
            R::File(n, d) => b.add_bytes(n.as_bytes().to_vec(), d.clone(), None, None).unwrap(),
            R::Dir(n) => b.add_directory(n.as_bytes().to_vec(), None, None).unwrap(),
            R::Encrypted(n, d) => {
                b.add_bytes(n.as_bytes().to_vec(), d.clone(), None, None).unwrap();
                b.set_entry_encryption(n.as_bytes(), Some(b"geheim".to_vec()), None).unwrap();
            }
            R::Symlink(n, t) => b
                .add_unix_symlink(n.as_bytes().to_vec(), t.as_bytes().to_vec(), false, None, None)
                .unwrap(),
        }
    }
    b.to_bytes().unwrap()
}

fn assert_matches(dest: &Path, items: &[R]) {
    for it in items {
        if let R::File(n, d) = it {
            let got = fs::read(dest.join(n)).unwrap_or_else(|e| panic!("{n} ontbreekt: {e}"));
            assert!(got == *d, "inhoud van {n} wijkt af");
        }
    }
}

fn mixed() -> Vec<R> {
    vec![
        R::Dir("map"),
        R::File("map/tekst.txt", text_bytes(200_000, 1)),
        R::File("map/sub/ruis.bin", random_bytes(500_000, 2)),
        R::File("los.bin", random_bytes(300_000, 3)),
        R::File("leeg.txt", Vec::new()),
    ]
}

fn big() -> Vec<R> {
    const NAMES: [&str; 8] = ["d0.bin", "d1.bin", "d2.bin", "d3.bin", "m/d4.bin", "m/d5.bin", "m/d6.bin", "m/d7.bin"];
    NAMES.iter().enumerate().map(|(i, n)| R::File(n, random_bytes(1 << 20, 50 + i as u64))).collect()
}

const VERSIONS: [(ArchiveVersion, &str); 2] = [(ArchiveVersion::Rar29, "rar4"), (ArchiveVersion::Rar50, "rar5")];

#[test]
fn format_is_detected_by_content() {
    let t = TempDir::new("rar-detect");
    let a = write_archive(t.path(), "heet_zip.zip", &build(ArchiveVersion::Rar50, false, false, &mixed()));
    assert_eq!(detect_format(&a).unwrap(), Format::Rar);
    let z = write_archive(t.path(), "echt.zip", &build_zip(&[file("a.txt", text_bytes(10, 1))]));
    assert_eq!(detect_format(&z).unwrap(), Format::Zip);
}

#[test]
fn normal_extract_all_variants() {
    for (v, label) in VERSIONS {
        for solid in [false, true] {
            for store in [false, true] {
                if solid && store {
                    continue; // the rars writer has no solid stored RAR4; pointless anyway
                }
                let t = TempDir::new(&format!("rar-normal-{label}-{solid}-{store}"));
                let items = mixed();
                let bytes = build(v, solid, store, &items);
                let a = write_archive(t.path(), "a.rar", &bytes);
                let dest = t.path().join("uit");
                let r = run(&a, &dest, &NORMAL).unwrap_or_else(|e| panic!("{label} solid={solid} store={store}: {e}"));
                assert!(r.problems.is_empty(), "{label}: {:?}", r.problems);
                assert_eq!(r.files, 4, "{label}");
                assert_matches(&dest, &items);
                assert!(dest.join("map").is_dir());
                assert_eq!(fs::read(&a).unwrap(), bytes, "{label}: archief gewijzigd");
            }
        }
    }
}

#[test]
fn consume_frees_and_deletes_all_variants() {
    for (v, label) in VERSIONS {
        for solid in [false, true] {
            let t = TempDir::new(&format!("rar-consume-{label}-{solid}"));
            let items = big();
            let bytes = build(v, solid, false, &items);
            let a = write_archive(t.path(), "a.rar", &bytes);
            let dest = t.path().join("uit");
            let opts = if solid { CONSUME_SOLID } else { CONSUME };
            let r = run(&a, &dest, &opts).unwrap_or_else(|e| panic!("{label} solid={solid}: {e}"));
            assert_matches(&dest, &items);
            assert!(r.problems.is_empty(), "{:?}", r.problems);
            assert!(r.archive_deleted && !a.exists(), "{label}");
            assert!(r.final_allocated.unwrap() <= 64 * 1024, "{label}: nog {:?} gealloceerd", r.final_allocated);
            assert!(r.peak < r.naive_peak(), "{label}: piek {} niet onder A+B {}", r.peak, r.naive_peak());
            let bound = r.archive_len + (1 << 20) + spacezip::max_pending_bytes(r.archive_len)
                + 8 * 64 * 1024 + 256 * 1024;
            assert!(r.peak <= bound, "{label} solid={solid}: piek {} boven {bound}", r.peak);
        }
    }
}

#[test]
fn solid_consume_needs_allow_solid() {
    let t = TempDir::new("rar-solid-refuse");
    let bytes = build(ArchiveVersion::Rar50, true, false, &mixed());
    let a = write_archive(t.path(), "a.rar", &bytes);
    match run(&a, &t.path().join("uit"), &CONSUME) {
        Err(Error::Refused(p)) => assert!(p.iter().any(|p| p.reason.contains("--allow-solid")), "{p:?}"),
        other => panic!("verwachtte Refused, kreeg {other:?}"),
    }
    assert_eq!(fs::read(&a).unwrap(), bytes);
    assert!(!t.path().join("uit").exists());
}

#[test]
fn encrypted_and_symlink_entries() {
    for (v, label) in VERSIONS {
        let t = TempDir::new(&format!("rar-skip-{label}"));
        let items = vec![
            R::File("a.txt", text_bytes(1000, 1)),
            R::Encrypted("geheim.txt", text_bytes(1000, 2)),
            R::Symlink("link", "a.txt"),
            R::File("b.txt", text_bytes(1000, 3)),
        ];
        let bytes = build(v, false, false, &items);
        let a = write_archive(t.path(), "a.rar", &bytes);
        let dest = t.path().join("uit");
        let r = run(&a, &dest, &NORMAL).unwrap();
        assert_eq!(r.files, 2, "{label}: {:?}", r.problems);
        assert_eq!(r.problems.len(), 2, "{label}: {:?}", r.problems);
        assert!(r.problems.iter().any(|p| p.name == "geheim.txt" && p.reason.contains("versleuteld")));
        assert!(r.problems.iter().any(|p| p.name == "link" && p.reason.contains("link")));
        assert!(!dest.join("geheim.txt").exists() && dest.join("link").symlink_metadata().is_err());
        assert_matches(&dest, &[items[0].clone(), items[3].clone()]);

        assert!(matches!(run(&a, &t.path().join("c"), &CONSUME), Err(Error::Refused(_))), "{label}");
        assert_eq!(fs::read(&a).unwrap(), bytes);
    }
}

#[test]
fn existing_files_and_case_duplicates() {
    let t = TempDir::new("rar-exist");
    let items = vec![R::File("a.txt", b"nieuw".to_vec()), R::File("Hoofd.txt", b"groot".to_vec()), R::File("hoofd.txt", b"klein".to_vec())];
    let bytes = build(ArchiveVersion::Rar50, false, false, &items);
    let a = write_archive(t.path(), "a.rar", &bytes);
    let dest = t.path().join("uit");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("a.txt"), b"oud").unwrap();
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"oud");
    assert_eq!(fs::read(dest.join("Hoofd.txt")).unwrap(), b"groot");
    assert!(matches!(run(&a, &t.path().join("c"), &CONSUME), Err(Error::Refused(_))));
    assert_eq!(fs::read(&a).unwrap(), bytes);
}

/// Offsets of each member's data, from the rars parser.
fn data_ranges(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let a = rars::ArchiveReader::read(bytes).unwrap();
    if let Some(r5) = a.as_rar50() {
        r5.files().map(|h| h.block.data_range.clone()).collect()
    } else {
        a.as_rar15_40().unwrap().files().map(|h| h.packed_range.clone()).collect()
    }
}

fn stored_four() -> Vec<R> {
    const NAMES: [&str; 4] = ["d0.bin", "d1.bin", "d2.bin", "d3.bin"];
    NAMES.iter().enumerate().map(|(i, n)| R::File(n, random_bytes(300_000, 300 + i as u64))).collect()
}

#[test]
fn damaged_entry_aborts_consume_and_rest_can_be_rescued() {
    for (v, label) in VERSIONS {
        let t = TempDir::new(&format!("rar-rescue-{label}"));
        let items = stored_four();
        let mut bytes = build(v, false, true, &items);
        let ranges = data_ranges(&bytes);
        bytes[ranges[2].start + 1000] ^= 0xFF;
        let a = write_archive(t.path(), "a.rar", &bytes);
        let dest = t.path().join("uit");

        match run(&a, &dest, &CONSUME) {
            Err(Error::ConsumeAborted { entry, freed_up_to, rescuable, report, .. }) => {
                assert_eq!(entry, "d2.bin", "{label}");
                assert!(rescuable, "{label}");
                assert_eq!(report.files, 2, "{label}");
                assert!(freed_up_to <= ranges[2].start as u64, "{label}: data van de kapotte entry vrijgegeven");
            }
            other => panic!("{label}: verwachtte ConsumeAborted, kreeg {other:?}"),
        }
        assert!(a.exists(), "{label}");
        assert!(!dest.join("d2.bin").exists(), "{label}: half bestand blijft staan");
        // Headers were kept, so the archive still opens: rescue the rest.
        let r = run(&a, &dest, &NORMAL).unwrap_or_else(|e| panic!("{label}: redden mislukt: {e}"));
        assert_eq!(fs::read(dest.join("d3.bin")).unwrap(), random_bytes(300_000, 303), "{label}");
        assert!(r.problems.iter().any(|p| p.name == "d2.bin"), "{label}: {:?}", r.problems);
        for i in [0, 1] {
            let R::File(n, d) = &items[i] else { unreachable!() };
            assert_eq!(&fs::read(dest.join(n)).unwrap(), d, "{label}: {n}");
        }
    }
}

#[test]
fn damaged_solid_entry_is_not_rescuable() {
    let t = TempDir::new("rar-solid-damage");
    let items = stored_four();
    let mut bytes = build(ArchiveVersion::Rar50, true, false, &items);
    let ranges = data_ranges(&bytes);
    let mid = (ranges[2].start + ranges[2].end) / 2;
    bytes[mid] ^= 0xFF;
    let a = write_archive(t.path(), "a.rar", &bytes);
    match run(&a, &t.path().join("uit"), &CONSUME_SOLID) {
        Err(Error::ConsumeAborted { rescuable, .. }) => assert!(!rescuable),
        other => panic!("verwachtte ConsumeAborted, kreeg {other:?}"),
    }
    assert!(a.exists());
}

#[test]
fn not_a_rar_is_fatal_and_untouched() {
    let t = TempDir::new("rar-bad");
    let mut bytes = b"Rar!\x1a\x07\x01\x00".to_vec();
    bytes.extend_from_slice(b"rommel rommel rommel");
    let a = write_archive(t.path(), "a.rar", &bytes);
    assert!(matches!(run(&a, &t.path().join("uit"), &CONSUME), Err(Error::Fatal(_))));
    assert_eq!(fs::read(&a).unwrap(), bytes);
}

// ---- fixtures made with WinRAR 7.10 ----

fn fixtures() -> PathBuf {
    // SPACEZIP_TEST_ROOT overrides the compile-time project path (cross-compiled runs).
    std::env::var_os("SPACEZIP_TEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .join("tests")
        .join("fixtures")
        .join("rar")
}

/// Expected output for the plain fixtures: the files in fixtures/rar/src.
fn assert_like_src(dest: &Path, with_secret: bool) {
    let src = fixtures().join("src");
    for rel in ["map/ruis.bin", "map/sub/tekst.txt", "ruis2.bin", "leeg.txt"] {
        assert_eq!(fs::read(dest.join(rel)).unwrap(), fs::read(src.join(rel)).unwrap(), "{rel}");
    }
    assert_eq!(dest.join("geheim.txt").exists(), with_secret);
}

fn copy_fixture(t: &TempDir, name: &str) -> PathBuf {
    let p = t.path().join(name);
    fs::copy(fixtures().join(name), &p).unwrap();
    p
}

#[test]
fn winrar_fixtures_normal_and_consume() {
    for (name, solid) in [("winrar5.rar", false), ("winrar5_solid.rar", true)] {
        let t = TempDir::new(&format!("winrar-{name}"));
        let a = fixtures().join(name);
        let dest = t.path().join("normaal");
        let r = run(&a, &dest, &NORMAL).unwrap();
        assert!(r.problems.is_empty(), "{name}: {:?}", r.problems);
        assert_like_src(&dest, false);

        let c = copy_fixture(&t, name);
        let opts = if solid { CONSUME_SOLID } else { CONSUME };
        let r = run(&c, &t.path().join("consume"), &opts).unwrap();
        assert!(r.archive_deleted, "{name}");
        assert_like_src(&t.path().join("consume"), false);
    }
}

#[test]
fn winrar_fixture_with_encrypted_file() {
    let t = TempDir::new("winrar-enc");
    let dest = t.path().join("uit");
    let r = run(&fixtures().join("winrar5_enc.rar"), &dest, &NORMAL).unwrap();
    assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
    assert_eq!(r.problems[0].name, "geheim.txt");
    assert_like_src(&dest, false);
    let c = copy_fixture(&t, "winrar5_enc.rar");
    assert!(matches!(run(&c, &t.path().join("c"), &CONSUME), Err(Error::Refused(_))));
}

#[test]
fn winrar_multivolume_normal_and_consume() {
    let t = TempDir::new("winrar-vol");
    let dest = t.path().join("uit");
    let first = fixtures().join("winrar5_vol.part1.rar");
    let r = run(&first, &dest, &NORMAL).unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_like_src(&dest, false);

    for i in 1..=6 {
        copy_fixture(&t, &format!("winrar5_vol.part{i}.rar"));
    }
    let c = t.path().join("winrar5_vol.part1.rar");
    // A set cannot be continued from the middle, so it needs --allow-solid.
    match run(&c, &t.path().join("c"), &CONSUME) {
        Err(Error::Refused(p)) => assert!(p.iter().any(|p| p.reason.contains("meerdelig")), "{p:?}"),
        other => panic!("verwachtte Refused, kreeg {other:?}"),
    }
    assert!(c.exists());

    let dest = t.path().join("consume");
    let r = run(&c, &dest, &CONSUME_SOLID).unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_like_src(&dest, false);
    assert!(r.archive_deleted);
    for i in 1..=6 {
        assert!(!t.path().join(format!("winrar5_vol.part{i}.rar")).exists(), "deel {i} staat er nog");
    }
    // The set is too small (about 330 KB) for a peak measurement to mean anything.
}

#[test]
fn cli_rar_consume_and_solid_flag() {
    let t = TempDir::new("rar-cli");
    let items = mixed();
    let solid = write_archive(t.path(), "solid.rar", &build(ArchiveVersion::Rar50, true, false, &items));
    let spacezip = |args: &[&std::ffi::OsStr]| Command::new(bin()).args(args).stdin(Stdio::null()).output().unwrap();
    let s = |x: &'static str| -> &'static std::ffi::OsStr { x.as_ref() };

    let o = spacezip(&[s("-q"), s("--consume"), s("--yes"), solid.as_os_str(), t.path().join("a").as_os_str()]);
    assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--allow-solid"));
    assert!(solid.exists());

    let o = spacezip(&[s("-q"), s("--consume"), s("--yes"), s("--allow-solid"), solid.as_os_str(), t.path().join("b").as_os_str()]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!solid.exists());
    assert_matches(&t.path().join("b"), &items);
    assert!(allocated_size(&t.path().join("b").join("los.bin")).unwrap() > 0);
}

#[test]
fn live_counter_follows_written_bytes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let t = TempDir::new("rar-live");
    let items = big();
    let a = write_archive(t.path(), "a.rar", &build(ArchiveVersion::Rar50, false, true, &items));
    let live = Arc::new(AtomicU64::new(0));
    let seen = live.clone();
    let mut at_entry = Vec::new();
    let r = spacezip::extract_live(&a, &t.path().join("uit"), &NORMAL, |p| {
        at_entry.push((p.written, seen.load(Ordering::Relaxed)))
    }, Some(live.clone()))
    .unwrap();
    assert_eq!(live.load(Ordering::Relaxed), r.written);
    assert!(at_entry.iter().all(|(w, l)| w == l), "{at_entry:?}");
}

#[test]
fn consume_resumes_after_a_crash() {
    for (version, tag) in VERSIONS {
        let t = TempDir::new(&format!("rar-resume-{tag}"));
        let items = big();
        let a = write_archive(t.path(), "a.rar", &build(version, false, true, &items));
        let dest = t.path().join("uit");
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = extract(&a, &dest, &CONSUME, |p| {
                if p.done == 6 {
                    panic!("gesimuleerde crash");
                }
            });
        }));
        assert!(r.is_err());
        assert!(allocated_size(&a).unwrap() < fs::metadata(&a).unwrap().len(), "{tag}: niets vrijgegeven");
        fs::write(dest.join("m/d6.bin"), b"half").unwrap();

        let r = run(&a, &dest, &CONSUME).unwrap();
        assert!(r.problems.is_empty(), "{tag}: {:?}", r.problems);
        assert!(r.resumed > 0, "{tag}: niets hervat");
        assert!(r.archive_deleted, "{tag}");
        assert_matches(&dest, &items);
    }
}
