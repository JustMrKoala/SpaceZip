//! Self-installer (Windows, current user only, no admin rights).
//!
//! `Setup.exe` is simply a copy of `spacezip.exe`: started under a name that
//! begins with "setup" and without arguments, it runs the interactive setup.
//! Installing means:
//! 1. copy the running exe to `%LOCALAPPDATA%\Programs\SpaceZip\spacezip.exe`,
//! 2. optionally add that folder to the user's `Path` (HKCU\Environment),
//! 3. optionally add the context menu: the classic registry verbs (see
//!    [`crate::context_menu`]) and, on Windows 11, an entry in the top level of
//!    the menu (see [`crate::package`]),
//! 4. register under HKCU\...\Uninstall\SpaceZip, so it can be removed from
//!    "Apps en onderdelen" (which runs `spacezip.exe uninstall --gui`, through
//!    rundll32 and the shell DLL when the build has it, so no console appears).
//!
//! Setup.exe is marked as a window program (see [`set_subsystem`]); the
//! installed copy is marked as a console program again.
//!
//! All registry locations hang off one prefix that stands in for HKCU. The
//! environment variable [`PREFIX_ENV`] moves them under a test key, which the
//! tests use so they never touch the real registry.

#[cfg(windows)]
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Environment variable: a key under HKCU that stands in for HKCU itself.
pub const PREFIX_ENV: &str = "SPACEZIP_REGISTRY_PREFIX";

const UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SpaceZip";

/// Where everything goes.
#[derive(Debug, Clone)]
pub struct Layout {
    pub install_dir: PathBuf,
    /// Root for the context menu (normally `Software\Classes`).
    pub classes_root: String,
    /// Key that holds the user's `Path` (normally `Environment`).
    pub env_key: String,
    /// "Apps en onderdelen" registration.
    pub uninstall_key: String,
    /// Tell running programs that the environment changed (off for test prefixes).
    pub broadcast: bool,
    /// Register the Windows 11 menu package (off for test prefixes: a package
    /// cannot be redirected to a test location).
    pub package: bool,
}

impl Layout {
    /// The real locations, or test locations when [`PREFIX_ENV`] is set.
    pub fn from_env(install_dir: Option<PathBuf>) -> Result<Layout, String> {
        let install_dir = match install_dir {
            Some(d) => d,
            None => default_install_dir()?,
        };
        let install_dir = if install_dir.is_absolute() {
            install_dir
        } else {
            std::env::current_dir().map_err(|e| e.to_string())?.join(install_dir)
        };
        match std::env::var(PREFIX_ENV) {
            Ok(prefix) => {
                let bad = prefix.is_empty()
                    || prefix.starts_with('\\')
                    || prefix.to_ascii_uppercase().starts_with("HKEY")
                    || prefix.split('\\').any(|p| p.is_empty() || p == "." || p == "..");
                if bad {
                    return Err(format!("{PREFIX_ENV} moet een pad onder HKCU zijn (kreeg '{prefix}')"));
                }
                Ok(Layout {
                    install_dir,
                    classes_root: format!(r"{prefix}\Software\Classes"),
                    env_key: format!(r"{prefix}\Environment"),
                    uninstall_key: format!(r"{prefix}\{UNINSTALL_SUBKEY}"),
                    broadcast: false,
                    package: false,
                })
            }
            Err(_) => Ok(Layout {
                install_dir,
                classes_root: crate::context_menu::DEFAULT_ROOT.to_string(),
                env_key: "Environment".into(),
                uninstall_key: UNINSTALL_SUBKEY.into(),
                broadcast: true,
                package: true,
            }),
        }
    }

    pub fn exe(&self) -> PathBuf {
        self.install_dir.join("spacezip.exe")
    }
}

fn default_install_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is niet gezet")?;
    Ok(PathBuf::from(base).join("Programs").join("SpaceZip"))
}

/// PE subsystem: a window program (Windows opens no console for it).
pub const SUBSYSTEM_GUI: u16 = 2;
/// PE subsystem: a console program.
pub const SUBSYSTEM_CONSOLE: u16 = 3;

/// Offset of the subsystem field in a PE file (the same for 32 and 64 bit).
fn subsystem_offset(bytes: &[u8]) -> Option<usize> {
    let pe = u32::from_le_bytes(bytes.get(0x3C..0x40)?.try_into().ok()?) as usize;
    if bytes.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    // Signature (4), file header (20), then the subsystem at 68 in the optional header.
    let off = pe + 4 + 20 + 68;
    bytes.get(off..off + 2)?;
    Some(off)
}

/// The subsystem of an exe, or None when it is no PE file.
pub fn subsystem(exe: &Path) -> io::Result<Option<u16>> {
    let bytes = std::fs::read(exe)?;
    Ok(subsystem_offset(&bytes).map(|o| u16::from_le_bytes([bytes[o], bytes[o + 1]])))
}

/// Sets the subsystem of an exe. Setup.exe is spacezip.exe marked as a window
/// program, so a double click opens no console window; the installed
/// spacezip.exe is marked back as a console program for the command line.
/// Returns false when the file is no PE file (and leaves it alone).
pub fn set_subsystem(exe: &Path, value: u16) -> io::Result<bool> {
    let mut bytes = std::fs::read(exe)?;
    let Some(o) = subsystem_offset(&bytes) else { return Ok(false) };
    if bytes[o..o + 2] != value.to_le_bytes() {
        bytes[o..o + 2].copy_from_slice(&value.to_le_bytes());
        std::fs::write(exe, bytes)?;
    }
    Ok(true)
}

/// True when this exe should act as the installer: its file name contains "setup"
/// (so "Setup.exe", "Setup (1).exe" after a second download, "SpaceZip-Setup.exe").
pub fn is_setup_name(exe: &Path) -> bool {
    exe.file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase().contains("setup"))
        .unwrap_or(false)
}

/// Which optional parts to install.
#[derive(Debug, Clone, Copy)]
pub struct Choices {
    pub path: bool,
    pub context_menu: bool,
}

/// The Windows 11 top level menu entry after an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModernMenu {
    /// Not asked for (no context menu chosen).
    NotChosen,
    /// This build has no shell DLL.
    NotInBuild,
    /// Files written, but the package not registered (test layout).
    FilesOnly,
    Registered,
    /// The UAC prompt to trust the certificate was declined.
    Declined,
    /// Registering failed (for example on Windows 10); the classic menu is there.
    Failed(String),
}

/// What `install` did.
#[derive(Debug)]
pub struct Installed {
    pub modern_menu: ModernMenu,
}

/// What `uninstall` did.
#[derive(Debug, Default)]
pub struct Removed {
    pub menu_entries: usize,
    pub path_entry: bool,
    pub registration: bool,
    /// The Windows 11 menu package was registered and is removed.
    pub package: bool,
    /// The exe deletes itself shortly after exit (it cannot while running).
    pub exe_deleted_later: bool,
    pub exe_deleted: bool,
}

/// Compares two folder paths the way Windows does (case-insensitive, no trailing `\`).
fn same_dir(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(b)
}

/// Adds `dir` to a `;`-separated path list if it is not in it yet.
pub fn path_with(list: &str, dir: &str) -> Option<String> {
    if list.split(';').any(|p| same_dir(p, dir)) {
        return None;
    }
    let trimmed = list.trim_end_matches(';');
    Some(if trimmed.is_empty() { dir.to_string() } else { format!("{trimmed};{dir}") })
}

/// Removes every occurrence of `dir` from a path list (keeps everything else as is).
pub fn path_without(list: &str, dir: &str) -> Option<String> {
    if !list.split(';').any(|p| same_dir(p, dir)) {
        return None;
    }
    Some(list.split(';').filter(|p| !same_dir(p, dir)).collect::<Vec<_>>().join(";"))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::registry::{self as reg, Value};

    fn dir_str(layout: &Layout) -> String {
        layout.install_dir.display().to_string()
    }

    fn broadcast_environment_change() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        };
        let env: Vec<u16> = "Environment".encode_utf16().chain(Some(0)).collect();
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(env.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                2000,
                None,
            );
        }
    }

    fn add_to_path(layout: &Layout) -> io::Result<bool> {
        let dir = dir_str(layout);
        let current = reg::read(&layout.env_key, "Path")?;
        let (text, expand) = match &current {
            Some(Value::Sz(s)) => (s.clone(), false),
            Some(Value::ExpandSz(s)) => (s.clone(), true),
            Some(Value::Dword(_)) => return Err(io::Error::other("Path in HKCU\\Environment is geen tekst")),
            // A new user Path is normally REG_EXPAND_SZ.
            None => (String::new(), true),
        };
        let Some(new) = path_with(&text, &dir) else { return Ok(false) };
        let v = if expand { Value::ExpandSz(new) } else { Value::Sz(new) };
        reg::write(&layout.env_key, &[("Path", v)])?;
        Ok(true)
    }

    fn remove_from_path(layout: &Layout) -> io::Result<bool> {
        let dir = dir_str(layout);
        let v = match reg::read(&layout.env_key, "Path")? {
            Some(Value::Sz(s)) => path_without(&s, &dir).map(Value::Sz),
            Some(Value::ExpandSz(s)) => path_without(&s, &dir).map(Value::ExpandSz),
            _ => None,
        };
        let Some(v) = v else { return Ok(false) };
        if v.as_str() == Some("") {
            reg::delete_value(&layout.env_key, "Path")?;
        } else {
            reg::write(&layout.env_key, &[("Path", v)])?;
        }
        Ok(true)
    }

    pub fn install(layout: &Layout, source: &Path, choices: Choices) -> io::Result<Installed> {
        let target = layout.exe();
        fs::create_dir_all(&layout.install_dir)?;
        let same = fs::canonicalize(source).ok().is_some_and(|s| fs::canonicalize(&target).ok() == Some(s));
        if !same {
            fs::copy(source, &target).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "kan {} niet schrijven: {e} (draait SpaceZip daar nog ergens?)",
                        target.display()
                    ),
                )
            })?;
            // Setup.exe is a window program; the command line needs a console one.
            set_subsystem(&target, SUBSYSTEM_CONSOLE)?;
        }
        let exe = target.display().to_string();
        // Without a console window: rundll32 starts the uninstall window through the DLL.
        let dll = layout.install_dir.join(crate::package::DLL_NAME);
        if crate::package::available() {
            crate::package::write_dll(&layout.install_dir)?;
        }
        let uninstall = if dll.is_file() {
            let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            format!("\"{windir}\\System32\\rundll32.exe\" \"{}\",Run uninstall --gui", dll.display())
        } else {
            format!("\"{exe}\" uninstall --gui")
        };

        if choices.path && add_to_path(layout)? && layout.broadcast {
            broadcast_environment_change();
        }
        let mut modern_menu = ModernMenu::NotChosen;
        if choices.context_menu {
            crate::context_menu::install(&layout.classes_root, &exe)?;
            modern_menu = if !crate::package::available() {
                ModernMenu::NotInBuild
            } else {
                crate::package::write_files(&layout.install_dir)?;
                if !layout.package {
                    ModernMenu::FilesOnly
                } else {
                    let trusted = if crate::package::cert_trusted() {
                        Ok(true)
                    } else {
                        crate::package::trust_cert(&layout.install_dir)
                    };
                    match trusted {
                        Ok(false) => ModernMenu::Declined,
                        Err(e) => ModernMenu::Failed(e.to_string()),
                        Ok(true) => match crate::package::register(&layout.install_dir) {
                            Ok(()) => ModernMenu::Registered,
                            Err(e) => ModernMenu::Failed(e.to_string()),
                        },
                    }
                }
            };
        }

        let size_kb = fs::metadata(&target).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
        reg::write(
            &layout.uninstall_key,
            &[
                ("DisplayName", Value::Sz("SpaceZip".into())),
                ("DisplayVersion", Value::Sz(env!("CARGO_PKG_VERSION").into())),
                ("DisplayIcon", Value::Sz(format!("\"{exe}\",0"))),
                ("InstallLocation", Value::Sz(dir_str(layout))),
                ("UninstallString", Value::Sz(uninstall)),
                ("QuietUninstallString", Value::Sz(format!("\"{exe}\" uninstall --yes"))),
                ("NoModify", Value::Dword(1)),
                ("NoRepair", Value::Dword(1)),
                ("EstimatedSize", Value::Dword(size_kb)),
            ],
        )?;
        Ok(Installed { modern_menu })
    }

    /// The install folder from the registration, if any.
    pub fn registered_dir(layout: &Layout) -> io::Result<Option<PathBuf>> {
        Ok(reg::read_string(&layout.uninstall_key, "InstallLocation")?.map(PathBuf::from))
    }

    pub fn uninstall(layout: &Layout, running_exe: &Path) -> io::Result<Removed> {
        let mut r = Removed {
            menu_entries: crate::context_menu::uninstall(&layout.classes_root)?,
            ..Default::default()
        };
        r.path_entry = remove_from_path(layout)?;
        if r.path_entry && layout.broadcast {
            broadcast_environment_change();
        }
        r.registration = reg::delete_tree(&layout.uninstall_key)?;
        if layout.package {
            // Not fatal: the rest is removed anyway, and a second uninstall retries.
            r.package = crate::package::unregister().unwrap_or(false);
        }
        // A DLL that Explorer still has loaded is deleted later with the exe.
        let dll_locked = !crate::package::remove_files(&layout.install_dir);

        let target = layout.exe();
        if target.exists() {
            let running_it = fs::canonicalize(running_exe).ok().is_some_and(|s| fs::canonicalize(&target).ok() == Some(s));
            if running_it || dll_locked {
                schedule_self_delete(&target, &layout.install_dir)?;
                r.exe_deleted_later = true;
            } else {
                fs::remove_file(&target)?;
                // Only removes the folder if nothing else is in it.
                let _ = fs::remove_dir(&layout.install_dir);
                r.exe_deleted = true;
            }
        } else if dll_locked {
            schedule_self_delete(&target, &layout.install_dir)?;
            r.exe_deleted_later = true;
        }
        Ok(r)
    }

    /// A running exe cannot delete itself on Windows. Start a hidden `cmd` that
    /// deletes only spacezip.exe, the shell DLL and their leftovers, retrying
    /// every two seconds for up to ten minutes (the uninstall window may still
    /// be open, and Explorer may hold the DLL a little longer), and then removes
    /// the folder if (and only if) it is empty.
    fn schedule_self_delete(exe: &Path, dir: &Path) -> io::Result<()> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        let dll = dir.join(crate::package::DLL_NAME);
        let old = dir.join(format!("{}.old", crate::package::DLL_NAME));
        let script = format!(
            "for /l %i in (1,1,300) do @(ping -n 3 127.0.0.1 >nul & del /f /q \"{exe}\" \"{dll}\" \"{old}\" 2>nul & if not exist \"{exe}\" if not exist \"{dll}\" (rmdir \"{dir}\" & exit))",
            exe = exe.display(),
            dll = dll.display(),
            old = old.display(),
            dir = dir.display()
        );
        std::process::Command::new(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()))
            .arg("/d")
            .arg("/c")
            .raw_arg(&script)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        Ok(())
    }
}

#[cfg(windows)]
pub use imp::{install, registered_dir, uninstall};

#[cfg(not(windows))]
pub fn install(_layout: &Layout, _source: &Path, _choices: Choices) -> io::Result<Installed> {
    Err(io::Error::other("de installer bestaat alleen voor Windows"))
}

#[cfg(not(windows))]
pub fn uninstall(_layout: &Layout, _running_exe: &Path) -> io::Result<Removed> {
    Err(io::Error::other("de installer bestaat alleen voor Windows"))
}

#[cfg(not(windows))]
pub fn registered_dir(_layout: &Layout) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_list_editing() {
        assert_eq!(path_with("", r"C:\sz").as_deref(), Some(r"C:\sz"));
        assert_eq!(path_with(r"C:\a;C:\b", r"C:\sz").as_deref(), Some(r"C:\a;C:\b;C:\sz"));
        assert_eq!(path_with(r"C:\a;", r"C:\sz").as_deref(), Some(r"C:\a;C:\sz"));
        assert_eq!(path_with(r"C:\a;c:\SZ\", r"C:\sz"), None);
        assert_eq!(path_without(r"C:\a;C:\sz;%USERPROFILE%\b", r"c:\sz\").as_deref(), Some(r"C:\a;%USERPROFILE%\b"));
        assert_eq!(path_without(r"C:\a", r"C:\sz"), None);
        assert_eq!(path_without(r"C:\sz", r"C:\sz").as_deref(), Some(""));
    }

    #[test]
    fn setup_name_detection() {
        assert!(is_setup_name(Path::new(r"C:\Downloads\Setup.exe")));
        assert!(is_setup_name(Path::new(r"C:\Downloads\SpaceZip-Setup.exe")));
        assert!(is_setup_name(Path::new(r"C:\Downloads\setup (1).exe")));
        assert!(!is_setup_name(Path::new(r"C:\x\spacezip.exe")));
    }
}
