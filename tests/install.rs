//! Installer tests. All registry writes go under a temporary
//! HKCU\Software\SpaceZipTest_install_* key (via SPACEZIP_REGISTRY_PREFIX), and
//! all files under the test temp dir. The real Path, Classes and Uninstall keys
//! are never touched.
#![cfg(windows)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::*;
use spacezip::context_menu::{self as cm, VERBS};
use spacezip::install::PREFIX_ENV;

struct TestPrefix(String);

impl TestPrefix {
    fn new() -> TestPrefix {
        static N: AtomicUsize = AtomicUsize::new(0);
        TestPrefix(format!(
            r"Software\SpaceZipTest_install_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ))
    }
    fn env_key(&self) -> String {
        format!(r"{}\Environment", self.0)
    }
    fn uninstall_key(&self) -> String {
        format!(r"{}\Software\Microsoft\Windows\CurrentVersion\Uninstall\SpaceZip", self.0)
    }
    fn shell_key(&self) -> String {
        cm::shell_key(&format!(r"{}\Software\Classes", self.0))
    }
}

impl Drop for TestPrefix {
    fn drop(&mut self) {
        let _ = cm::delete_test_root(&self.0);
    }
}

fn run(exe: &Path, args: &[&str], prefix: &TestPrefix) -> Output {
    Command::new(exe)
        .args(args)
        .env(PREFIX_ENV, &prefix.0)
        .env_remove(cm::ROOT_ENV)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn reg_add(key: &str, name: &str, ty: &str, data: &str) {
    let st = Command::new("reg")
        .args(["add", &format!(r"HKCU\{key}"), "/v", name, "/t", ty, "/d", data, "/f"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
}

fn reg_query(key: &str, name: &str) -> String {
    let o = Command::new("reg")
        .args(["query", &format!(r"HKCU\{key}"), "/v", name])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// A "downloaded" Setup.exe: a copy of the built binary under that name.
fn setup_exe(t: &TempDir) -> PathBuf {
    let dl = t.path().join("Downloads");
    fs::create_dir_all(&dl).unwrap();
    let p = dl.join("Setup.exe");
    fs::copy(bin(), &p).unwrap();
    // As installer/build-setup.ps1 makes it: a window program.
    assert!(spacezip::install::set_subsystem(&p, spacezip::install::SUBSYSTEM_GUI).unwrap());
    p
}

fn wait_until_gone(p: &Path) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if !p.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

#[test]
fn double_click_installs_through_the_window_and_uninstalls_again() {
    let t = TempDir::new("setup-window");
    let prefix = TestPrefix::new();
    let setup = setup_exe(&t);
    // The window installs into %LOCALAPPDATA%\Programs\SpaceZip: a test folder here.
    let local = t.path().join("LocalAppData");
    fs::create_dir_all(&local).unwrap();
    let windowed = |exe: &Path, args: &[&str]| {
        Command::new(exe)
            .args(args)
            .env(PREFIX_ENV, &prefix.0)
            .env("LOCALAPPDATA", &local)
            .env(spacezip::setup_ui::AUTO_ENV, "1")
            .env_remove(cm::ROOT_ENV)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let o = windowed(&setup, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let exe = local.join("Programs").join("SpaceZip").join("spacezip.exe");
    assert!(exe.is_file());
    // The installed copy is a console program again, for the command line.
    assert_eq!(spacezip::install::subsystem(&exe).unwrap(), Some(spacezip::install::SUBSYSTEM_CONSOLE));
    let un = prefix.uninstall_key();
    let cmd = cm::read_string(&un, "UninstallString").unwrap().unwrap();
    if spacezip::package::available() {
        // Through rundll32 and the DLL, so that no console window appears.
        let dll = exe.with_file_name(spacezip::package::DLL_NAME);
        assert!(cmd.ends_with(&format!("rundll32.exe\" \"{}\",Run uninstall --gui", dll.display())), "{cmd}");
    } else {
        assert_eq!(cmd, format!("\"{}\" uninstall --gui", exe.display()));
    }
    assert!(cm::read_string(&format!(r"{}\{}", prefix.shell_key(), VERBS[0].key), "").unwrap().is_some());

    // What "Apps en onderdelen" starts: the installed exe removes itself.
    let o = windowed(&exe, &["uninstall", "--gui"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(cm::read_string(&un, "DisplayName").unwrap(), None);
    assert!(wait_until_gone(&exe), "spacezip.exe is niet verwijderd");
}

#[test]
fn full_install_and_self_uninstall() {
    let t = TempDir::new("setup-full");
    let prefix = TestPrefix::new();
    let setup = setup_exe(&t);
    let inst = t.path().join("Programs").join("SpaceZip");
    let inst_s = inst.display().to_string();
    let original_path = r"C:\bestaand;%USERPROFILE%\tools";
    reg_add(&prefix.env_key(), "Path", "REG_EXPAND_SZ", original_path);

    let o = run(&setup, &["install", "--yes", "--dir", &inst_s], &prefix);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let exe = inst.join("spacezip.exe");
    assert_eq!(fs::metadata(&exe).unwrap().len(), fs::metadata(&setup).unwrap().len());

    // Path: appended, type kept as REG_EXPAND_SZ.
    let path = cm::read_string(&prefix.env_key(), "Path").unwrap().unwrap();
    assert_eq!(path, format!("{original_path};{inst_s}"));
    assert!(reg_query(&prefix.env_key(), "Path").contains("REG_EXPAND_SZ"));

    // Apps en onderdelen.
    let un = prefix.uninstall_key();
    assert_eq!(cm::read_string(&un, "DisplayName").unwrap().as_deref(), Some("SpaceZip"));
    let uninstall = cm::read_string(&un, "UninstallString").unwrap().unwrap();
    assert!(uninstall.ends_with(" uninstall --gui"), "{uninstall}");
    assert_eq!(cm::read_string(&un, "InstallLocation").unwrap().as_deref(), Some(inst_s.as_str()));

    // Context menu points at the installed exe, not at Setup.exe.
    let cmd = cm::read_string(&format!(r"{}\{}\command", prefix.shell_key(), VERBS[0].key), "")
        .unwrap()
        .unwrap();
    assert!(cmd.starts_with(&format!("\"{}\"", exe.display())), "{cmd}");

    // The installed program works, and installing again changes nothing in Path.
    let o = run(&exe, &["--version"], &prefix);
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("spacezip "));
    let o = run(&setup, &["install", "--yes", "--dir", &inst_s], &prefix);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(cm::read_string(&prefix.env_key(), "Path").unwrap().unwrap(), format!("{original_path};{inst_s}"));

    // Uninstall as "Apps en onderdelen" does: the installed exe removes itself.
    let o = run(&exe, &["uninstall", "--yes"], &prefix);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("over enkele seconden"));
    assert!(wait_until_gone(&exe), "spacezip.exe is niet verwijderd");
    assert!(wait_until_gone(&inst), "installatiemap is niet verwijderd");
    assert_eq!(cm::read_string(&prefix.env_key(), "Path").unwrap().as_deref(), Some(original_path));
    assert!(reg_query(&prefix.env_key(), "Path").contains("REG_EXPAND_SZ"));
    assert_eq!(cm::read_string(&un, "DisplayName").unwrap(), None);
    assert_eq!(
        cm::read_string(&format!(r"{}\{}", prefix.shell_key(), VERBS[0].key), "").unwrap(),
        None
    );
}

#[test]
fn optional_parts_can_be_skipped_and_foreign_files_stay() {
    let t = TempDir::new("setup-minimal");
    let prefix = TestPrefix::new();
    let setup = setup_exe(&t);
    let inst = t.path().join("Eigen map");
    let inst_s = inst.display().to_string();

    let o = run(&setup, &["install", "--yes", "--no-path", "--no-context-menu", "--dir", &inst_s], &prefix);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(inst.join("spacezip.exe").exists());
    assert_eq!(cm::read_string(&prefix.env_key(), "Path").unwrap(), None);
    assert_eq!(cm::read_string(&format!(r"{}\{}", prefix.shell_key(), VERBS[0].key), "").unwrap(), None);
    assert!(cm::read_string(&prefix.uninstall_key(), "DisplayName").unwrap().is_some());

    // Something of the user's own in the install folder must survive uninstall.
    fs::write(inst.join("notities.txt"), b"van mij").unwrap();
    // Uninstall from another copy (not the installed exe): deleted right away.
    let o = run(&setup, &["uninstall", "--yes"], &prefix);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("spacezip.exe verwijderd"));
    assert!(!inst.join("spacezip.exe").exists());
    assert_eq!(fs::read(inst.join("notities.txt")).unwrap(), b"van mij");
    assert_eq!(cm::read_string(&prefix.uninstall_key(), "DisplayName").unwrap(), None);
}

#[test]
fn uninstall_without_yes_and_without_terminal_does_nothing() {
    let t = TempDir::new("setup-un-noterm");
    let prefix = TestPrefix::new();
    let setup = setup_exe(&t);
    let inst = t.path().join("inst");
    let inst_s = inst.display().to_string();
    assert_eq!(run(&setup, &["install", "--yes", "--dir", &inst_s], &prefix).status.code(), Some(0));
    let o = run(&inst.join("spacezip.exe"), &["uninstall"], &prefix);
    assert_eq!(o.status.code(), Some(2));
    assert!(inst.join("spacezip.exe").exists());
    // Clean up the test install.
    assert_eq!(run(&setup, &["uninstall", "--yes"], &prefix).status.code(), Some(0));
}

#[test]
fn bad_prefix_is_rejected() {
    let t = TempDir::new("setup-badprefix");
    let setup = setup_exe(&t);
    let o = Command::new(&setup)
        .args(["install", "--yes", "--dir", &t.path().join("x").display().to_string()])
        .env(PREFIX_ENV, r"HKEY_LOCAL_MACHINE\Software")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(!t.path().join("x").exists());
}
