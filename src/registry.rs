//! Small HKCU-only registry helpers (Windows). Every key is relative to
//! HKEY_CURRENT_USER; nothing here can reach HKLM.

use std::io;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows::core::PCWSTR;

/// A registry value as SpaceZip uses them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Sz(String),
    /// String with %VARIABLES%, as the user's `Path` usually is.
    ExpandSz(String),
    Dword(u32),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Sz(s) | Value::ExpandSz(s) => Some(s),
            Value::Dword(_) => None,
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn check(e: WIN32_ERROR, what: &str) -> io::Result<()> {
    if e.is_ok() {
        Ok(())
    } else {
        let os = io::Error::from_raw_os_error(e.0 as i32);
        Err(io::Error::new(os.kind(), format!("{what}: {os}")))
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

fn open(key: &str, access: REG_SAM_FLAGS) -> io::Result<Option<Key>> {
    let mut h = HKEY::default();
    let k = wide(key);
    let e = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, access, &mut h) };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(e, &format!("kan HKCU\\{key} niet openen"))?;
    Ok(Some(Key(h)))
}

/// Creates `key` if needed and sets the given values (empty name = default value).
pub fn write(key: &str, values: &[(&str, Value)]) -> io::Result<()> {
    let mut h = HKEY::default();
    let k = wide(key);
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
        &format!("kan HKCU\\{key} niet aanmaken"),
    )?;
    let h = Key(h);
    for (name, value) in values {
        let n = wide(name);
        let (ty, data): (REG_VALUE_TYPE, Vec<u8>) = match value {
            Value::Sz(s) => (REG_SZ, wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()),
            Value::ExpandSz(s) => (REG_EXPAND_SZ, wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()),
            Value::Dword(d) => (REG_DWORD, d.to_le_bytes().to_vec()),
        };
        check(
            unsafe { RegSetValueExW(h.0, PCWSTR(n.as_ptr()), None, ty, Some(&data)) },
            &format!("kan waarde '{name}' in HKCU\\{key} niet zetten"),
        )?;
    }
    Ok(())
}

/// Reads a value; `None` if the key or the value does not exist. Types other
/// than string, expandable string and DWORD are reported as an error.
pub fn read(key: &str, name: &str) -> io::Result<Option<Value>> {
    let Some(h) = open(key, KEY_QUERY_VALUE)? else {
        return Ok(None);
    };
    let n = wide(name);
    let mut len = 0u32;
    let mut ty = REG_VALUE_TYPE::default();
    let e = unsafe { RegQueryValueExW(h.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(e, &format!("kan waarde '{name}' in HKCU\\{key} niet lezen"))?;
    let mut buf = vec![0u8; len as usize + 2];
    let e = unsafe {
        RegQueryValueExW(h.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len))
    };
    check(e, &format!("kan waarde '{name}' in HKCU\\{key} niet lezen"))?;
    buf.truncate(len as usize);
    let text = || {
        let mut w: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        while w.last() == Some(&0) {
            w.pop();
        }
        String::from_utf16_lossy(&w)
    };
    Ok(Some(match ty {
        REG_SZ => Value::Sz(text()),
        REG_EXPAND_SZ => Value::ExpandSz(text()),
        REG_DWORD if buf.len() >= 4 => Value::Dword(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
        other => {
            return Err(io::Error::other(format!(
                "waarde '{name}' in HKCU\\{key} heeft een onverwacht type ({})",
                other.0
            )));
        }
    }))
}

/// Reads a string value (either string type); `None` if missing.
pub fn read_string(key: &str, name: &str) -> io::Result<Option<String>> {
    Ok(read(key, name)?.and_then(|v| v.as_str().map(str::to_string)))
}

/// Deletes one value. Returns false if it did not exist.
pub fn delete_value(key: &str, name: &str) -> io::Result<bool> {
    let Some(h) = open(key, KEY_SET_VALUE)? else {
        return Ok(false);
    };
    let n = wide(name);
    let e = unsafe { RegDeleteValueW(h.0, PCWSTR(n.as_ptr())) };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    check(e, &format!("kan waarde '{name}' in HKCU\\{key} niet verwijderen"))?;
    Ok(true)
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
