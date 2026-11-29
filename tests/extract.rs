mod common;

use std::fs;

use common::*;
use spacezip::{Error, Options, Report, allocated_size, extract};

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

fn run(archive: &std::path::Path, dest: &std::path::Path, opts: &Options) -> Result<Report, Error> {
    extract(archive, dest, opts, |_| {})
}

fn mixed_items() -> Vec<Item> {
    vec![
        Item::Dir("map/".into()),
        file("map/tekst.txt", text_bytes(300_000, 1)),
        stored("map/sub/ruis.bin", random_bytes(700_000, 2)),
        file("los.bin", random_bytes(1_200_000, 3)),
        file("leeg.txt", Vec::new()),
    ]
}

/// Large enough that the effect of hole punching is far above cluster granularity.
fn big_items() -> Vec<Item> {
    (0..8)
        .map(|i| {
            if i % 2 == 0 {
                stored(&format!("deel{i}.bin"), random_bytes(1 << 20, 100 + i))
            } else {
                file(&format!("dir/deel{i}.bin"), random_bytes(1 << 20, 100 + i))
            }
        })
        .collect()
}

#[test]
fn normal_extract_matches_sources_and_leaves_archive() {
    let t = TempDir::new("normal");
    let items = mixed_items();
    let bytes = build_zip(&items);
    let archive = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("uit");

    let r = run(&archive, &dest, &NORMAL).unwrap();
    assert_files_match(&dest, &items);
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.files, 4);
    assert!(dest.join("map").is_dir());
    assert_eq!(fs::read(&archive).unwrap(), bytes, "archief is gewijzigd");
    assert!(!r.archive_deleted);
    assert_eq!(r.peak, r.naive_peak());
}

#[test]
fn consume_matches_sources_frees_archive_and_lowers_peak() {
    let t = TempDir::new("consume");
    let items = big_items();
    let bytes = build_zip(&items);
    let archive = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("uit");

    // Independent peak measurement from the progress callback (after each punch).
    let mut sampled_after = 0u64;
    let r = extract(&archive, &dest, &CONSUME, |p| {
        sampled_after = sampled_after.max(p.archive_allocated + p.written);
    })
    .unwrap();

    assert_files_match(&dest, &items);
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert!(r.archive_deleted);
    assert!(!archive.exists());
    let final_alloc = r.final_allocated.unwrap();
    assert!(final_alloc <= 64 * 1024, "archief nog {final_alloc} bytes gealloceerd");

    let biggest = 1u64 << 20;
    assert!(r.peak < r.naive_peak(), "piek {} niet lager dan A+B {}", r.peak, r.naive_peak());
    // The peak should be about one entry (plus the bounded amount waiting for
    // background syncs) above the archive size, not a whole archive.
    let pending = spacezip::max_pending_bytes(r.archive_len);
    assert!(
        r.peak <= r.archive_len + biggest + pending + 256 * 1024,
        "piek {} te hoog (archief {}, grootste entry {biggest})",
        r.peak,
        r.archive_len
    );
    assert!(sampled_after <= r.peak);
}

#[test]
fn consume_and_normal_give_identical_output() {
    let t = TempDir::new("identiek");
    let items = mixed_items();
    let bytes = build_zip(&items);
    let a1 = write_archive(t.path(), "a.zip", &bytes);
    let a2 = write_archive(t.path(), "kopie.zip", &bytes);
    run(&a1, &t.path().join("normaal"), &NORMAL).unwrap();
    run(&a2, &t.path().join("consume"), &CONSUME).unwrap();
    assert_files_match(&t.path().join("normaal"), &items);
    assert_files_match(&t.path().join("consume"), &items);
}

#[test]
fn data_descriptors_are_handled() {
    let t = TempDir::new("descriptor");
    let items = big_items();
    let bytes = build_zip_streaming(&items);
    let h = local_header(&bytes, 0);
    assert!(h.flags & 0x0008 != 0, "testdata gebruikt geen data descriptor");
    assert_eq!(h.compressed_size, 0, "lokale header zou geen grootte moeten hebben");

    let a1 = write_archive(t.path(), "a.zip", &bytes);
    let a2 = write_archive(t.path(), "b.zip", &bytes);
    run(&a1, &t.path().join("n"), &NORMAL).unwrap();
    assert_files_match(&t.path().join("n"), &items);
    let r = run(&a2, &t.path().join("c"), &CONSUME).unwrap();
    assert_files_match(&t.path().join("c"), &items);
    assert!(r.peak < r.naive_peak());
}

#[test]
fn zip64_entries_are_handled() {
    let t = TempDir::new("zip64");
    let items: Vec<Item> = (0..4)
        .map(|i| zip64(&format!("groot{i}.bin"), random_bytes(600_000, 200 + i)))
        .collect();
    for (label, bytes) in [("seek", build_zip(&items)), ("stream", build_zip_streaming(&items))] {
        let h = local_header(&bytes, 0);
        assert!(has_extra_field(&h.extra, 0x0001), "{label}: geen zip64 extra field");
        let a = write_archive(t.path(), &format!("{label}.zip"), &bytes);
        let dest = t.path().join(label);
        let r = run(&a, &dest, &CONSUME).unwrap();
        assert_files_match(&dest, &items);
        assert!(r.archive_deleted);
    }
}

#[test]
fn encrypted_entry_is_skipped_in_normal_mode() {
    let t = TempDir::new("enc");
    let items = vec![
        file("a.txt", text_bytes(1000, 1)),
        Item::Encrypted("geheim.txt".into(), text_bytes(1000, 2)),
        file("b.txt", text_bytes(1000, 3)),
    ];
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let dest = t.path().join("uit");
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 2);
    assert_eq!(r.problems.len(), 1);
    assert_eq!(r.problems[0].name, "geheim.txt");
    assert!(r.problems[0].reason.contains("versleuteld"));
    assert!(!dest.join("geheim.txt").exists());
    assert_files_match(&dest, &[items[0].clone(), items[2].clone()]);
}

#[test]
fn consume_refuses_when_an_entry_would_be_lost() {
    let cases: Vec<(&str, Item)> = vec![
        ("versleuteld", Item::Encrypted("geheim.txt".into(), text_bytes(1000, 2))),
        ("symlink", Item::Symlink("link".into(), "a.txt".into())),
    ];
    for (label, bad) in cases {
        let t = TempDir::new(label);
        let items = vec![file("a.txt", random_bytes(200_000, 1)), bad];
        let bytes = build_zip(&items);
        let a = write_archive(t.path(), "a.zip", &bytes);
        let dest = t.path().join("uit");
        match run(&a, &dest, &CONSUME) {
            Err(Error::Refused(p)) => assert_eq!(p.len(), 1, "{label}: {p:?}"),
            other => panic!("{label}: verwachtte Refused, kreeg {other:?}"),
        }
        assert_eq!(fs::read(&a).unwrap(), bytes, "{label}: archief is gewijzigd");
        // At least the logical size is allocated (Linux rounds up to whole blocks).
        assert!(allocated_size(&a).unwrap() >= bytes.len() as u64, "{label}: archief is vrijgegeven");
        assert!(!dest.exists(), "{label}: doelmap is toch aangemaakt");
    }
}

#[test]
fn symlink_is_skipped_with_warning() {
    let t = TempDir::new("symlink");
    let items = vec![
        file("a.txt", text_bytes(100, 1)),
        Item::Symlink("link".into(), "a.txt".into()),
    ];
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let dest = t.path().join("uit");
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.problems.len(), 1);
    assert!(r.problems[0].reason.contains("symbolische link"));
    assert!(dest.join("link").symlink_metadata().is_err());
}

#[test]
fn path_traversal_and_absolute_paths_are_rejected() {
    let t = TempDir::new("traversal");
    let items = vec![
        file("xx/ontsnapt.txt", text_bytes(100, 1)),
        file("_absoluut.txt", text_bytes(100, 2)),
        file("goed.txt", text_bytes(100, 3)),
    ];
    let mut bytes = build_zip(&items);
    assert_eq!(patch(&mut bytes, b"xx/ontsnapt.txt", b"../ontsnapt.txt"), 2);
    assert_eq!(patch(&mut bytes, b"_absoluut.txt", b"/absoluut.txt"), 2);
    let a = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("diep").join("uit");

    let r = run(&a, &dest, &NORMAL).unwrap();
    // "../" is rejected; a leading "/" is made relative by the zip crate and stays inside dest.
    assert_eq!(r.files, 2);
    assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
    assert_eq!(r.problems[0].name, "../ontsnapt.txt");
    assert!(r.problems[0].reason.contains("onveilig pad"));
    assert!(!t.path().join("diep").join("ontsnapt.txt").exists());
    assert!(dest.join("absoluut.txt").exists());
    assert!(dest.join("goed.txt").exists());

    // And consume refuses, leaving the archive intact.
    assert!(matches!(run(&a, &t.path().join("c"), &CONSUME), Err(Error::Refused(_))));
    assert_eq!(fs::read(&a).unwrap(), bytes);
}

#[test]
fn exact_duplicate_names_are_detected() {
    let t = TempDir::new("dubbel");
    // The writer refuses exact duplicates, so rename the second entry afterwards.
    // The zip crate then only exposes the last of the two.
    let items = vec![
        file("dup1.txt", b"eerste".to_vec()),
        file("dup2.txt", b"tweede".to_vec()),
        file("ander.txt", b"anders".to_vec()),
    ];
    let mut bytes = build_zip(&items);
    assert_eq!(patch(&mut bytes, b"dup2.txt", b"dup1.txt"), 2);
    let a = write_archive(t.path(), "a.zip", &bytes);

    let dest = t.path().join("normaal");
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 2);
    assert_eq!(r.problems.len(), 1, "{:?}", r.problems);
    assert_eq!(r.problems[0].name, "(archief)");
    assert!(r.problems[0].reason.contains("dezelfde naam"));
    assert_eq!(fs::read(dest.join("dup1.txt")).unwrap(), b"tweede");

    // Consume refuses, because the hidden first version would be freed unseen.
    match run(&a, &t.path().join("c"), &CONSUME) {
        Err(Error::Refused(p)) => assert!(p[0].reason.contains("--overwrite"), "{p:?}"),
        other => panic!("verwachtte Refused, kreeg {other:?}"),
    }
    assert_eq!(fs::read(&a).unwrap(), bytes);

    // With --overwrite (last one wins) consume goes ahead.
    let over = Options {
        consume: true,
        overwrite: true,
        allow_solid: false,
    };
    let dest = t.path().join("over");
    let r = run(&a, &dest, &over).unwrap();
    assert!(r.archive_deleted);
    assert_eq!(fs::read(dest.join("dup1.txt")).unwrap(), b"tweede");
}

#[test]
fn case_only_duplicates_keep_last_with_overwrite() {
    let t = TempDir::new("hoofdletter-over");
    let items = vec![
        file("Hoofd.txt", b"groot".to_vec()),
        file("hoofd.txt", b"klein".to_vec()),
    ];
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let dest = t.path().join("uit");
    let over = Options {
        consume: false,
        overwrite: true,
        allow_solid: false,
    };
    let r = run(&a, &dest, &over).unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(fs::read(dest.join("hoofd.txt")).unwrap(), b"klein");
}

#[test]
fn case_only_duplicates_without_patching() {
    let t = TempDir::new("hoofdletter");
    let items = vec![
        file("Hoofd.txt", b"groot".to_vec()),
        file("hoofd.txt", b"klein".to_vec()),
    ];
    let bytes = build_zip(&items);
    let a = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("uit");
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.problems.len(), 1);
    assert!(r.problems[0].reason.contains("dubbele naam"));
    // The first spelling is written (also the name that exists on case-sensitive Linux).
    assert_eq!(fs::read(dest.join("Hoofd.txt")).unwrap(), b"groot");
    assert!(!dest.join("hoofd.txt").exists() || cfg!(windows));

    assert!(matches!(run(&a, &t.path().join("c"), &CONSUME), Err(Error::Refused(_))));
    assert_eq!(fs::read(&a).unwrap(), bytes);
}

#[test]
fn existing_files_are_kept_unless_overwrite() {
    let t = TempDir::new("bestaand");
    let items = vec![file("a.txt", b"nieuw".to_vec()), file("b.txt", b"ook nieuw".to_vec())];
    let bytes = build_zip(&items);
    let a = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("uit");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("a.txt"), b"oud").unwrap();

    let r = run(&a, &dest, &NORMAL).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.problems.len(), 1);
    assert!(r.problems[0].reason.contains("bestaat al"));
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"oud");

    // Consume refuses instead of silently freeing a.txt's data.
    fs::remove_file(dest.join("b.txt")).unwrap();
    assert!(matches!(run(&a, &dest, &CONSUME), Err(Error::Refused(_))));
    assert_eq!(fs::read(&a).unwrap(), bytes);

    let over = Options {
        consume: true,
        overwrite: true,
        allow_solid: false,
    };
    let r = run(&a, &dest, &over).unwrap();
    assert!(r.problems.is_empty());
    assert_files_match(&dest, &items);
    assert!(r.archive_deleted);
}

#[test]
fn not_a_zip_is_fatal_and_untouched() {
    let t = TempDir::new("geenzip");
    let a = write_archive(t.path(), "a.zip", b"dit is geen zip");
    assert!(matches!(run(&a, &t.path().join("uit"), &CONSUME), Err(Error::Fatal(_))));
    assert_eq!(fs::read(&a).unwrap(), b"dit is geen zip");
}

#[test]
fn corrupt_entry_aborts_consume_with_partial_state() {
    let t = TempDir::new("corrupt");
    let items: Vec<Item> = (0..4)
        .map(|i| stored(&format!("d{i}.bin"), random_bytes(300_000, 300 + i)))
        .collect();
    let mut bytes = build_zip(&items);
    // Flip a byte inside the stored data of the third entry, so its CRC fails.
    let archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.clone())).unwrap();
    let mut starts: Vec<u64> = (0..archive.len())
        .map(|i| archive.by_index_data(i).unwrap().header_start())
        .collect();
    starts.sort();
    let target = starts[2] as usize + 200;
    bytes[target] ^= 0xFF;
    let a = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("uit");

    match run(&a, &dest, &CONSUME) {
        Err(Error::ConsumeAborted {
            entry,
            freed_up_to,
            report,
            ..
        }) => {
            assert_eq!(entry, "d2.bin");
            assert_eq!(report.files, 2);
            assert!(freed_up_to <= starts[2], "data van de kapotte entry is vrijgegeven");
            // freed_up_to may still be 0 here: earlier entries are only freed
            // once their background sync has finished.
        }
        other => panic!("verwachtte ConsumeAborted, kreeg {other:?}"),
    }
    assert!(a.exists(), "archief is verwijderd ondanks fout");
    assert!(!dest.join("d2.bin").exists(), "half bestand is blijven staan");
    // The remaining intact entry can still be rescued in normal mode.
    let r = run(&a, &dest, &NORMAL).unwrap();
    assert!(dest.join("d3.bin").exists());
    assert_eq!(fs::read(dest.join("d3.bin")).unwrap(), random_bytes(300_000, 303));
    assert!(r.problems.iter().any(|p| p.name == "d2.bin"));
}

#[test]
fn live_counter_follows_written_bytes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let t = TempDir::new("live");
    let items = vec![stored("groot.bin", random_bytes(3 << 20, 9)), file("klein.txt", text_bytes(5000, 2))];
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let live = Arc::new(AtomicU64::new(0));
    let seen = live.clone();
    let mut at_entry = Vec::new();
    let r = spacezip::extract_live(&a, &t.path().join("uit"), &NORMAL, |p| {
        at_entry.push((p.written, seen.load(Ordering::Relaxed)))
    }, Some(live.clone()))
    .unwrap();
    assert_eq!(live.load(Ordering::Relaxed), r.written);
    assert_eq!(at_entry.len(), 2);
    assert!(at_entry.iter().all(|(w, l)| w == l), "{at_entry:?}");
}

/// Runs consume and stops it hard after `after` entries, as a crash would.
fn crash_after(archive: &std::path::Path, dest: &std::path::Path, opts: &Options, after: usize) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = extract(archive, dest, opts, |p| {
            if p.done == after {
                panic!("gesimuleerde crash");
            }
        });
    }));
    assert!(r.is_err(), "de run had moeten crashen");
}

#[test]
fn consume_resumes_after_a_crash() {
    let t = TempDir::new("resume-zip");
    let items: Vec<Item> = (0..8).map(|i| file(&format!("d{i}.bin"), random_bytes(2 << 20, 30 + i))).collect();
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let dest = t.path().join("uit");
    crash_after(&a, &dest, &CONSUME, 6);
    assert!(a.exists());
    // The archive start is freed, and a half written file is left over.
    assert!(allocated_size(&a).unwrap() < fs::metadata(&a).unwrap().len());
    fs::write(dest.join("d6.bin"), b"half").unwrap();

    let r = run(&a, &dest, &CONSUME).unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert!(r.resumed > 0, "niets hervat");
    assert!(r.archive_deleted && !a.exists());
    assert_files_match(&dest, &items);
}

#[test]
fn resume_needs_the_same_folder() {
    let t = TempDir::new("resume-elders");
    let items: Vec<Item> = (0..8).map(|i| file(&format!("d{i}.bin"), random_bytes(2 << 20, 40 + i))).collect();
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    crash_after(&a, &t.path().join("uit"), &CONSUME, 6);
    match run(&a, &t.path().join("ergens-anders"), &CONSUME) {
        Err(Error::Fatal(e)) => assert!(e.to_string().contains("dezelfde doelmap"), "{e}"),
        other => panic!("verwacht weigering, kreeg {other:?}"),
    }
}
