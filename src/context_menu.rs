//! Explorer context menu for `.zip` files (Windows, current user only).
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
        args: r#"--here --pause "%1""#,
    },
    Verb {
        key: "SpaceZip.ExtractToFolder",
        label: "SpaceZip: Uitpakken naar map",
        args: r#"--to-folder --pause "%1""#,
    },
    // No --yes: the console window asks for confirmation before anything is freed.
    Verb {
        key: "SpaceZip.ExtractAndDelete",
        label: "SpaceZip: Uitpakken en archief verwijderen",
        args: r#"--to-folder --consume --pause "%1""#,
    },
];

/// The registry root to use: [`ROOT_ENV`] if set, otherwise [`DEFAULT_ROOT`].
pub fn root_from_env() -> Result<String, String> {
    match std::env::var(ROOT_ENV) {
        Ok(r) => validate_root(&r).map(|_| r),
        Err(_) => Ok(DEFAULT_ROOT.to_string()),
    }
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

/// Key (relative to HKCU) that holds the verbs.
pub fn shell_key(root: &str) -> String {
    format!(r"{root}\SystemFileAssociations\.zip\shell")
}

/// A key with the string values to write in it (empty name = default value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValues {
    pub key: String,
    pub values: Vec<(String, String)>,
}

/// Everything `install` writes, without writing it. Used for `--dry-run` and tests.
pub fn plan(root: &str, exe: &str) -> Vec<KeyValues> {
    let base = shell_key(root);
    let mut out = Vec::new();
    for v in &VERBS {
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
mod reg {
    use super::*;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::System::Registry::*;
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn check(e: WIN32_ERROR, what: &str) -> io::Result<()> {
        if e.is_ok() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::Error::from_raw_os_error(e.0 as i32).kind(),
                format!("{what}: {}", io::Error::from_raw_os_error(e.0 as i32)),
            ))
        }
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    pub fn write(kv: &KeyValues) -> io::Result<()> {
        let mut h = HKEY::default();
        let k = wide(&kv.key);
        check(
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(k.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut h,
                    None,
                )
            },
            &format!("kan HKCU\\{} niet aanmaken", kv.key),
        )?;
        let key = Key(h);
        for (name, value) in &kv.values {
            let n = wide(name);
            let data: Vec<u8> = wide(value).iter().flat_map(|c| c.to_le_bytes()).collect();
            check(
                unsafe { RegSetValueExW(key.0, PCWSTR(n.as_ptr()), None, REG_SZ, Some(&data)) },
                &format!("kan waarde '{name}' in HKCU\\{} niet zetten", kv.key),
            )?;
        }
        Ok(())
    }

    /// Deletes a key and everything below it. Returns false if it did not exist.
    pub fn delete_tree(key: &str) -> io::Result<bool> {
        let k = wide(key);
        let e = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        check(e, &format!("kan HKCU\\{key} niet verwijderen"))?;
        // RegDeleteTreeW removes the subtree but leaves the key itself.
        let e = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
        if e != ERROR_FILE_NOT_FOUND {
            check(e, &format!("kan HKCU\\{key} niet verwijderen"))?;
        }
        Ok(true)
    }

    /// Reads a string value, `None` if the key or value does not exist.
    pub fn read_string(key: &str, name: &str) -> io::Result<Option<String>> {
        let mut h = HKEY::default();
        let k = wide(key);
        let e = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, KEY_QUERY_VALUE, &mut h) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(e, &format!("kan HKCU\\{key} niet openen"))?;
        let key_h = Key(h);
        let n = wide(name);
        let mut len = 0u32;
        let e = unsafe { RegQueryValueExW(key_h.0, PCWSTR(n.as_ptr()), None, None, None, Some(&mut len)) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(e, "kan waarde niet lezen")?;
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let e = unsafe {
            RegQueryValueExW(key_h.0, PCWSTR(n.as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len))
        };
        check(e, "kan waarde niet lezen")?;
        buf.truncate(len as usize / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Ok(Some(String::from_utf16_lossy(&buf)))
    }
}

/// Writes all verbs. Existing SpaceZip verbs are replaced.
#[cfg(windows)]
pub fn install(root: &str, exe: &str) -> io::Result<Vec<KeyValues>> {
    validate_root(root).map_err(io::Error::other)?;
    let p = plan(root, exe);
    for kv in &p {
        reg::write(kv)?;
    }
    Ok(p)
}

/// Removes the SpaceZip verbs (and nothing else). Returns how many were present.
#[cfg(windows)]
pub fn uninstall(root: &str) -> io::Result<usize> {
    validate_root(root).map_err(io::Error::other)?;
    let base = shell_key(root);
    let mut n = 0;
    for v in &VERBS {
        if reg::delete_tree(&format!(r"{base}\{}", v.key))? {
            n += 1;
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
        assert_eq!(p.len(), 6);
        let cmds: Vec<&String> = p
            .iter()
            .filter(|kv| kv.key.ends_with(r"\command"))
            .map(|kv| &kv.values[0].1)
            .collect();
        assert_eq!(cmds.len(), 3);
        for c in &cmds {
            assert!(c.starts_with(r#""C:\Program Files\sz\spacezip.exe" "#), "{c}");
            assert!(c.ends_with(r#""%1""#), "{c}");
        }
        // Only the delete verb consumes, and it never skips the confirmation.
        assert_eq!(cmds.iter().filter(|c| c.contains("--consume")).count(), 1);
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
