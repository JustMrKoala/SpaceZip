//! The Windows 11 context menu entry: the shell DLL plus a sparse package.
//!
//! Windows 11 only puts an entry in the top level of the context menu for an
//! `IExplorerCommand` from an app with package identity. The DLL (crate
//! `shell/`) is that command; the sparse package (`installer/sparse`) holds only
//! a manifest that names the DLL and the file types, and points at the install
//! folder as its "external location". It is installed for the current user only.
//!
//! Windows only installs such a package when it is signed by a trusted
//! certificate. It is signed with the self-signed certificate CN=SpaceZip (see
//! installer/make-msix.ps1). Setup adds that certificate's public part to the
//! computer's "Trusted People" once, which needs one UAC confirmation.
//!
//! Both are embedded in spacezip.exe. The DLL is only there when the build had
//! `SPACEZIP_SHELL_DLL` set (see `build.rs`); otherwise [`available`] is false
//! and the installer keeps to the classic menu.

use std::io;
use std::path::Path;

/// The shell DLL, or empty when this build has none.
pub const SHELL_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spacezip_shell.dll"));
/// The sparse package (made by installer/make-msix.ps1).
pub const MSIX: &[u8] = include_bytes!("../installer/sparse/SpaceZip.msix");
/// Public part of the certificate the package is signed with.
pub const CERT: &[u8] = include_bytes!("../installer/sparse/SpaceZip.cer");
pub const CERT_THUMBPRINT: &str = include_str!("../installer/sparse/SpaceZip.thumbprint");
pub const CERT_NAME: &str = "SpaceZip.cer";

pub const DLL_NAME: &str = "spacezip_shell.dll";
pub const MSIX_NAME: &str = "SpaceZip.msix";
pub const PACKAGE_NAME: &str = "SpaceZip.ContextMenu";
pub const PACKAGE_PUBLISHER: &str = "CN=SpaceZip";

/// Whether this build carries the shell DLL.
pub fn available() -> bool {
    !SHELL_DLL.is_empty()
}

/// Writes the DLL and the package file into the install folder. An old DLL
/// that Explorer still has loaded cannot be overwritten, but it can be renamed;
/// the renamed copy is removed at the next install or uninstall.
pub fn write_files(dir: &Path) -> io::Result<()> {
    write_dll(dir)?;
    std::fs::write(dir.join(CERT_NAME), CERT)?;
    std::fs::write(dir.join(MSIX_NAME), MSIX)
}

/// Writes only the DLL. Setup always does that when the build has it, because
/// "Apps en onderdelen" starts the uninstall window through it (rundll32), so
/// that no console window appears.
pub fn write_dll(dir: &Path) -> io::Result<()> {
    let dll = dir.join(DLL_NAME);
    let old = dir.join(format!("{DLL_NAME}.old"));
    let _ = std::fs::remove_file(&old);
    if std::fs::read(&dll).ok().as_deref() != Some(SHELL_DLL) {
        if dll.exists() && std::fs::remove_file(&dll).is_err() {
            std::fs::rename(&dll, &old)?;
        }
        std::fs::write(&dll, SHELL_DLL)?;
    }
    Ok(())
}

/// Removes the files of [`write_files`]. A DLL that Explorer still has loaded
/// stays behind; the caller deletes it later together with the exe.
pub fn remove_files(dir: &Path) -> bool {
    let _ = std::fs::remove_file(dir.join(MSIX_NAME));
    let _ = std::fs::remove_file(dir.join(CERT_NAME));
    let _ = std::fs::remove_file(dir.join(format!("{DLL_NAME}.old")));
    let dll = dir.join(DLL_NAME);
    !dll.exists() || std::fs::remove_file(&dll).is_ok()
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Foundation::Uri;
    use windows::Management::Deployment::{AddPackageOptions, DeploymentResult, PackageManager};
    use windows::core::HSTRING;

    fn uri(path: &Path) -> io::Result<Uri> {
        // file:///C:/dir/ (a trailing slash marks a folder).
        let mut s = path.display().to_string().replace('\\', "/");
        if path.is_dir() && !s.ends_with('/') {
            s.push('/');
        }
        Uri::CreateUri(&HSTRING::from(format!("file:///{s}"))).map_err(io::Error::other)
    }

    fn check(result: windows::core::Result<DeploymentResult>, what: &str) -> io::Result<()> {
        match result {
            Ok(_) => Ok(()),
            Err(e) => Err(io::Error::other(format!("{what}: {}", e.message()))),
        }
    }

    /// Registers the sparse package for the current user, with `dir` (which
    /// must hold the DLL and the package file) as external location.
    pub fn register(dir: &Path) -> io::Result<()> {
        let pm = PackageManager::new().map_err(io::Error::other)?;
        let options = AddPackageOptions::new().map_err(io::Error::other)?;
        options.SetExternalLocationUri(&uri(dir)?).map_err(io::Error::other)?;
        options.SetForceUpdateFromAnyVersion(true).map_err(io::Error::other)?;
        let op = pm
            .AddPackageByUriAsync(&uri(&dir.join(MSIX_NAME))?, &options)
            .map_err(io::Error::other)?;
        check(op.join(), "pakket registreren")
    }

    fn certutil() -> std::path::PathBuf {
        let windir = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        std::path::PathBuf::from(windir).join("System32").join("certutil.exe")
    }

    /// Whether the computer already trusts the signing certificate. Reading
    /// the computer's certificate store needs no admin rights.
    pub fn cert_trusted() -> bool {
        use std::os::windows::process::CommandExt;
        std::process::Command::new(certutil())
            .args(["-store", "TrustedPeople", CERT_THUMBPRINT])
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Adds the certificate (written to `dir` by [`write_files`]) to the
    /// computer's Trusted People. Windows shows one UAC prompt. Returns false
    /// when that was declined.
    pub fn trust_cert(dir: &Path) -> io::Result<bool> {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
        use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let file = HSTRING::from(certutil().as_os_str());
        let params = HSTRING::from(format!("-addstore TrustedPeople \"{}\"", dir.join(CERT_NAME).display()));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: windows::core::w!("runas"),
            lpFile: windows::core::PCWSTR(file.as_ptr()),
            lpParameters: windows::core::PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
            // ERROR_CANCELLED: the UAC prompt was declined.
            if e.code().0 as u32 == 0x8007_04C7 {
                return Ok(false);
            }
            return Err(io::Error::other(e));
        }
        let mut code = 1u32;
        unsafe {
            if WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0 {
                let _ = GetExitCodeProcess(info.hProcess, &mut code);
            }
            let _ = CloseHandle(info.hProcess);
        }
        if code != 0 {
            return Err(io::Error::other(format!("certutil kon het certificaat niet toevoegen (code {code})")));
        }
        Ok(true)
    }

    /// Removes the package for the current user. Returns whether it was there.
    pub fn unregister() -> io::Result<bool> {
        let pm = PackageManager::new().map_err(io::Error::other)?;
        let found = pm
            .FindPackagesByUserSecurityIdNamePublisher(
                &HSTRING::new(),
                &HSTRING::from(PACKAGE_NAME),
                &HSTRING::from(PACKAGE_PUBLISHER),
            )
            .map_err(io::Error::other)?;
        let mut any = false;
        for p in found {
            let full = p.Id().and_then(|id| id.FullName()).map_err(io::Error::other)?;
            let op = pm.RemovePackageAsync(&full).map_err(io::Error::other)?;
            check(op.join(), "pakket verwijderen")?;
            any = true;
        }
        Ok(any)
    }
}

#[cfg(windows)]
pub use imp::{cert_trusted, register, trust_cert, unregister};
