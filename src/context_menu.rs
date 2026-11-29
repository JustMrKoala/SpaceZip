//! Explorer context menu for archives (Windows, current user only).
//!
//! The verbs are written under
//! `HKCU\<root>\SystemFileAssociations\.zip\shell\SpaceZip.*`, where `<root>`
//! is `Software\Classes` by default. `SystemFileAssociations` is used instead of
//! `.zip\shell` because Explorer ignores verbs on the extension key when `.zip`
//! has a ProgID (on Windows it does: `CompressedFolder`), while verbs under
//! `SystemFileAssociations\.zip` show up whatever program owns `.zip`.
//!
//! Only HKCU is ever touched (no admin rights needed), and only the keys listed
//! in [`VERBS`]. The root can be redirected with the environment variable
//! [`ROOT_ENV`], which the tests use so they never touch the real
//! `Software\Classes`.

use std::io;

/// Environment variable that replaces `Software\Classes` (relative to HKCU).
pub const ROOT_ENV: &str = "SPACEZIP_REGISTRY_ROOT";
pub const DEFAULT_ROOT: &str = r"Software\Classes";

/// One context menu entry.
pub struct Verb {
    pub key: &'static str,
    pub label: &'static str,
    /// Arguments after the executable; `%1` is the clicked archive.
    pub args: &'static str,
}

pub const VERBS: [Verb; 3] = [
    Verb {
        key: "SpaceZip.ExtractHere",
        label: "SpaceZip: Hier uitpakken",
        args: r#"--here --popup "%1""#,
    },
    Verb {
        key: "SpaceZip.ExtractToFolder",
        label: "SpaceZip: Uitpakken naar map",
        args: r#"--to-folder --popup "%1""#,
    },
    // No --yes: the popup asks for confirmation before anything is freed.
    Verb {
        key: "SpaceZip.ExtractAndDelete",
        label: "SpaceZip: Uitpakken en archief verwijderen",
        args: r#"--to-folder --consume --popup "%1""#,
    },
];

/// The registry root to use: [`ROOT_ENV`] if set, else `<prefix>\Software\Classes`
/// when [`crate::install::PREFIX_ENV`] is set, otherwise [`DEFAULT_ROOT`].
pub fn root_from_env() -> Result<String, String> {
    if let Ok(r) = std::env::var(ROOT_ENV) {
        return validate_root(&r).map(|_| r);
    }
    if let Ok(p) = std::env::var(crate::install::PREFIX_ENV) {
        let r = format!(r"{p}\Software\Classes");
        return validate_root(&r).map(|_| r);
    }
    Ok(DEFAULT_ROOT.to_string())
}

fn validate_root(root: &str) -> Result<(), String> {
    let bad = root.is_empty()
        || root.starts_with('\\')
        || root.to_ascii_uppercase().starts_with("HKEY")
        || root.split('\\').any(|p| p.is_empty() || p == "." || p == "..");
    if bad {
        Err(format!(
            "{ROOT_ENV} moet een pad onder HKCU zijn, zoals Software\\SpaceZipTest (kreeg '{root}')"
        ))
    } else {
        Ok(())
    }
}

/// File types that get the menu.
pub const EXTENSIONS: [&str; 13] = [".zip", ".rar", ".7z", ".tar", ".gz", ".tgz", ".xz", ".txz", ".zst", ".tzst", ".bz2", ".tbz2", ".001"];

/// Key (relative to HKCU) that holds the verbs for `.zip`.
pub fn shell_key(root: &str) -> String {
    shell_key_for(root, ".zip")
}

/// Key (relative to HKCU) that holds the verbs for one extension.
pub fn shell_key_for(root: &str, ext: &str) -> String {
    format!(r"{root}\SystemFileAssociations\{ext}\shell")
}

/// A key with the string values to write in it (empty name = default value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValues {
    pub key: String,
    pub values: Vec<(String, String)>,
}

/// Everything `install` writes, without writing it. Used for `--dry-run` and tests.
pub fn plan(root: &str, exe: &str) -> Vec<KeyValues> {
    let mut out = Vec::new();
    for (ext, v) in EXTENSIONS.iter().flat_map(|e| VERBS.iter().map(move |v| (e, v))) {
        let base = shell_key_for(root, ext);
        out.push(KeyValues {
            key: format!(r"{base}\{}", v.key),
            values: vec![
                (String::new(), v.label.to_string()),
                ("Icon".into(), format!("\"{exe}\",0")),
            ],
        });
        out.push(KeyValues {
            key: format!(r"{base}\{}\command", v.key),
            values: vec![(String::new(), format!("\"{exe}\" {}", v.args))],
        });
    }
    out
}

#[cfg(windows)]
use crate::registry as reg;

/// Writes all verbs. Existing SpaceZip verbs are replaced.
#[cfg(windows)]
pub fn install(root: &str, exe: &str) -> io::Result<Vec<KeyValues>> {
    validate_root(root).map_err(io::Error::other)?;
    let p = plan(root, exe);
    for kv in &p {
        let values: Vec<(&str, reg::Value)> = kv
            .values
            .iter()
            .map(|(n, v)| (n.as_str(), reg::Value::Sz(v.clone())))
            .collect();
        reg::write(&kv.key, &values)?;
    }
    Ok(p)
}

/// Removes the SpaceZip verbs (and nothing else), for every extension.
/// Returns how many were present.
#[cfg(windows)]
pub fn uninstall(root: &str) -> io::Result<usize> {
    validate_root(root).map_err(io::Error::other)?;
    let mut n = 0;
    for ext in EXTENSIONS {
        let base = shell_key_for(root, ext);
        for v in &VERBS {
            if reg::delete_tree(&format!(r"{base}\{}", v.key))? {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// Reads a string value under HKCU (for tests and `--dry-run` comparisons).
#[cfg(windows)]
pub fn read_string(key: &str, name: &str) -> io::Result<Option<String>> {
    reg::read_string(key, name)
}

/// Deletes an arbitrary key tree under HKCU. Only meant for test cleanup of a
/// test root; refuses the default root.
#[cfg(windows)]
pub fn delete_test_root(root: &str) -> io::Result<bool> {
    validate_root(root).map_err(io::Error::other)?;
    if root.eq_ignore_ascii_case(DEFAULT_ROOT) || !root.to_ascii_lowercase().contains("test") {
        return Err(io::Error::other("weigert een root zonder 'test' in de naam te verwijderen"));
    }
    reg::delete_tree(root)
}

#[cfg(not(windows))]
pub fn install(_root: &str, _exe: &str) -> io::Result<Vec<KeyValues>> {
    Err(io::Error::other("het contextmenu bestaat alleen op Windows"))
}

#[cfg(not(windows))]
pub fn uninstall(_root: &str) -> io::Result<usize> {
    Err(io::Error::other("het contextmenu bestaat alleen op Windows"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_has_three_verbs_with_quoted_paths() {
        let p = plan(r"Software\SpaceZipTest", r"C:\Program Files\sz\spacezip.exe");
        assert_eq!(p.len(), 6 * EXTENSIONS.len());
        let cmds: Vec<&String> = p
            .iter()
            .filter(|kv| kv.key.ends_with(r"\command"))
            .map(|kv| &kv.values[0].1)
            .collect();
        assert_eq!(cmds.len(), 3 * EXTENSIONS.len());
        for c in &cmds {
            assert!(c.starts_with(r#""C:\Program Files\sz\spacezip.exe" "#), "{c}");
            assert!(c.ends_with(r#""%1""#), "{c}");
        }
        // Only the delete verb consumes, and it never skips the confirmation.
        assert_eq!(cmds.iter().filter(|c| c.contains("--consume")).count(), EXTENSIONS.len());
        assert!(cmds.iter().all(|c| !c.contains("--yes") && !c.contains(" -y")));
        assert!(p[0].key.starts_with(r"Software\SpaceZipTest\SystemFileAssociations\.zip\shell\SpaceZip."));
    }

    #[test]
    fn root_validation() {
        assert!(validate_root(r"Software\SpaceZipTest").is_ok());
        for bad in ["", r"\Software", r"HKEY_LOCAL_MACHINE\Software", r"Software\..\x", r"Software\\x"] {
            assert!(validate_root(bad).is_err(), "{bad}");
        }
    }
}
