mod common;

use std::fs;
use std::process::{Command, Output, Stdio};

use common::*;

fn spacezip(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(bin())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn s(x: &str) -> &std::ffi::OsStr {
    x.as_ref()
}

#[test]
fn help_and_version() {
    let o = spacezip(&[s("--help")]);
    assert_eq!(o.status.code(), Some(0));
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("GEBRUIK"));
    assert!(text.contains("EXITCODES"));
    let o = spacezip(&[s("-V")]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("spacezip "));
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(spacezip(&[]).status.code(), Some(2));
    assert_eq!(spacezip(&[s("a.zip")]).status.code(), Some(2));
    assert_eq!(spacezip(&[s("a.zip"), s("uit"), s("--bestaatniet")]).status.code(), Some(2));
}

#[test]
fn consume_without_yes_and_without_terminal_does_nothing() {
    let t = TempDir::new("cli-noyes");
    let bytes = build_zip(&[file("a.txt", text_bytes(1000, 1))]);
    let a = write_archive(t.path(), "a.zip", &bytes);
    let dest = t.path().join("uit");
    let o = spacezip(&[a.as_os_str(), dest.as_os_str(), s("--consume")]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--yes"));
    assert_eq!(fs::read(&a).unwrap(), bytes);
    assert!(!dest.exists());
}

#[test]
fn consume_with_yes_extracts_and_deletes() {
    let t = TempDir::new("cli-yes");
    let items = vec![file("a.txt", text_bytes(5000, 1)), stored("b.bin", random_bytes(300_000, 2))];
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let dest = t.path().join("uit");
    let o = spacezip(&[s("--consume"), s("--yes"), s("-q"), a.as_os_str(), dest.as_os_str()]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!a.exists());
    assert_files_match(&dest, &items);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("gemeten piek"));
    assert!(out.contains("archief verwijderd"));
}

#[test]
fn progress_is_printed_unless_quiet() {
    let t = TempDir::new("cli-progress");
    let items = vec![file("a.txt", text_bytes(5000, 1)), file("b.txt", text_bytes(5000, 2))];
    let a = write_archive(t.path(), "a.zip", &build_zip(&items));
    let o = spacezip(&[a.as_os_str(), t.path().join("uit").as_os_str()]);
    assert_eq!(o.status.code(), Some(0));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("[1/2]") && err.contains("[2/2]"), "{err}");
    let o = spacezip(&[s("-q"), s("--overwrite"), a.as_os_str(), t.path().join("uit").as_os_str()]);
    assert_eq!(o.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&o.stderr).contains("[1/2]"));
}

#[test]
fn skipped_entries_exit_1_and_refused_consume_exit_3() {
    let t = TempDir::new("cli-codes");
    let items = vec![
        file("a.txt", text_bytes(1000, 1)),
        Item::Encrypted("geheim.txt".into(), text_bytes(1000, 2)),
    ];
    let bytes = build_zip(&items);
    let a = write_archive(t.path(), "a.zip", &bytes);
    let o = spacezip(&[a.as_os_str(), t.path().join("n").as_os_str()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("geheim.txt"));

    let o = spacezip(&[s("--consume"), s("-y"), a.as_os_str(), t.path().join("c").as_os_str()]);
    assert_eq!(o.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&o.stderr).contains("geweigerd"));
    assert_eq!(fs::read(&a).unwrap(), bytes);
}

#[test]
fn here_and_to_folder_pick_the_destination() {
    let t = TempDir::new("cli-here");
    let items = vec![file("binnen/a.txt", text_bytes(500, 1))];
    let a = write_archive(t.path(), "pakket.v2.zip", &build_zip(&items));

    let o = spacezip(&[s("-q"), s("--to-folder"), a.as_os_str()]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert_files_match(&t.path().join("pakket.v2"), &items);

    let o = spacezip(&[s("-q"), s("--here"), a.as_os_str()]);
    assert_eq!(o.status.code(), Some(0));
    assert_files_match(t.path(), &items);

    // Menu command for "Uitpakken en archief verwijderen" without a terminal: refuses.
    let o = spacezip(&[s("--to-folder"), s("--consume"), s("--pause"), a.as_os_str()]);
    assert_eq!(o.status.code(), Some(2));
    assert!(a.exists());

    assert_eq!(spacezip(&[s("--here"), s("--to-folder"), a.as_os_str()]).status.code(), Some(2));
    assert_eq!(spacezip(&[s("--here"), a.as_os_str(), s("uit")]).status.code(), Some(2));
}

#[test]
fn missing_archive_exit_3() {
    let t = TempDir::new("cli-missing");
    let o = spacezip(&[t.path().join("weg.zip").as_os_str(), t.path().join("uit").as_os_str()]);
    assert_eq!(o.status.code(), Some(3));
}
