//! Context menu tests. They only ever use a test root under
//! HKCU\Software\SpaceZipTest_<pid>_<n>, never the real Software\Classes.
#![cfg(windows)]

mod common;

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use spacezip::context_menu::{self as cm, ROOT_ENV, VERBS};

/// A unique test root that is removed again on drop.
struct TestRoot(String);

impl TestRoot {
    fn new() -> TestRoot {
        static N: AtomicUsize = AtomicUsize::new(0);
        let r = format!(
            r"Software\SpaceZipTest_{}_{}\Classes",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        );
        assert!(!r.eq_ignore_ascii_case(cm::DEFAULT_ROOT));
        TestRoot(r)
    }
    fn top(&self) -> String {
        self.0.trim_end_matches(r"\Classes").to_string()
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = cm::delete_test_root(&self.top());
    }
}

fn spacezip(args: &[&str], root: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_spacezip"))
        .args(args)
        .env(ROOT_ENV, root)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn install_and_uninstall_in_test_root() {
    let root = TestRoot::new();
    let exe = r"C:\Pad met spaties\spacezip.exe";
    let written = cm::install(&root.0, exe).unwrap();
    assert_eq!(written.len(), 6 * cm::EXTENSIONS.len());

    let base = cm::shell_key(&root.0);
    for ext in cm::EXTENSIONS {
        for v in &VERBS {
            let key = format!(r"{}\{}", cm::shell_key_for(&root.0, ext), v.key);
            assert_eq!(cm::read_string(&key, "").unwrap().as_deref(), Some(v.label), "{ext}");
            let cmd = cm::read_string(&format!(r"{key}\command"), "").unwrap().unwrap();
            assert_eq!(cmd, format!("\"{exe}\" {}", v.args));
        }
    }
    assert!(cm::EXTENSIONS.contains(&".rar"));
    let labels: Vec<&str> = VERBS.iter().map(|v| v.label).collect();
    assert!(labels.iter().any(|l| l.contains("Hier uitpakken")));
    assert!(labels.iter().any(|l| l.contains("Uitpakken naar map")));
    assert!(labels.iter().any(|l| l.contains("archief verwijderen")));

    // Installing twice is fine, uninstall removes exactly our three verbs.
    cm::install(&root.0, exe).unwrap();
    assert_eq!(cm::uninstall(&root.0).unwrap(), 3 * cm::EXTENSIONS.len());
    for v in &VERBS {
        assert_eq!(cm::read_string(&format!(r"{base}\{}", v.key), "").unwrap(), None);
    }
    assert_eq!(cm::uninstall(&root.0).unwrap(), 0);
}

#[test]
fn uninstall_leaves_other_verbs_alone() {
    let root = TestRoot::new();
    // Something another program put there.
    let other = format!(r"{}\AnderProgramma", cm::shell_key(&root.0));
    cm::install(&root.0, "x.exe").unwrap();
    // Use install's writer indirectly: write a foreign key via `reg add`.
    let st = Command::new("reg")
        .args(["add", &format!(r"HKCU\{other}"), "/ve", "/d", "Iets anders", "/f"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(cm::uninstall(&root.0).unwrap(), 3 * cm::EXTENSIONS.len());
    assert_eq!(cm::read_string(&other, "").unwrap().as_deref(), Some("Iets anders"));
}

#[test]
fn cli_install_dry_run_and_uninstall() {
    let root = TestRoot::new();
    let o = spacezip(&["install-context-menu", "--dry-run"], &root.0);
    assert_eq!(o.status.code(), Some(0));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("dry run"), "{out}");
    assert!(out.contains(&root.0));
    let base = cm::shell_key(&root.0);
    assert_eq!(cm::read_string(&format!(r"{base}\{}", VERBS[0].key), "").unwrap(), None, "dry run schreef toch");

    let o = spacezip(&["install-context-menu"], &root.0);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let cmd = cm::read_string(&format!(r"{base}\{}\command", VERBS[2].key), "").unwrap().unwrap();
    assert!(cmd.contains(env!("CARGO_BIN_EXE_spacezip").split('\\').last().unwrap()));
    assert!(cmd.contains("--consume") && !cmd.contains("--yes"));

    let o = spacezip(&["uninstall-context-menu"], &root.0);
    assert_eq!(o.status.code(), Some(0));
    let removed = format!("{} SpaceZip-optie", 3 * cm::EXTENSIONS.len());
    assert!(String::from_utf8_lossy(&o.stdout).contains(&removed));
}

#[test]
fn bad_root_is_rejected() {
    for bad in [r"HKEY_LOCAL_MACHINE\Software", r"\Software", r"Software\..\Classes"] {
        let o = spacezip(&["install-context-menu"], bad);
        assert_eq!(o.status.code(), Some(2), "{bad}");
    }
}
