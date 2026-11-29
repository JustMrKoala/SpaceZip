//! SpaceZip in the top level of the Windows 11 context menu.
//!
//! Windows 11 only shows registry verbs (see `src/context_menu.rs` in the main
//! crate) under "Show more options". The top level accepts nothing but an
//! `IExplorerCommand` COM object from an app with package identity. This DLL is
//! that object; the sparse package in `installer/sparse` gives it the identity
//! and tells Explorer which file types it belongs to.
//!
//! The DLL does no extracting itself. Invoking an item starts `spacezip.exe`,
//! which sits next to the DLL, with the same arguments the classic menu uses.
//!
//! Two environment variables exist for the tests:
//! [`EXE_ENV`] replaces the path of `spacezip.exe`, and when [`LOG_ENV`] is set
//! an invoke appends the command line to that file instead of starting a process.

#![cfg(windows)]
#![allow(non_snake_case)]
// The linker notes that the COM exports should be PRIVATE; harmless.
#![allow(linker_messages)]

use std::cell::Cell;
use std::ffi::{OsString, c_void};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, HINSTANCE, HMODULE, S_FALSE,
    S_OK,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand,
    IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
    SHStrDupW, SIGDN_FILESYSPATH,
};
use windows_core::{BOOL, GUID, HRESULT, HSTRING, Interface, PWSTR, Ref, Result, implement};

/// Class id of the menu entry. The sparse package manifest names the same one.
pub const CLSID_SPACEZIP: GUID = GUID::from_u128(0x5FDE8DA1_7D9C_4ADB_8032_42640E7BD1FC);

/// Replaces the path of `spacezip.exe` (tests only).
pub const EXE_ENV: &str = "SPACEZIP_SHELL_EXE";
/// When set, invokes are written to this file instead of starting a process (tests only).
pub const LOG_ENV: &str = "SPACEZIP_SHELL_LOG";

/// Extensions the menu appears for, lower case and without the dot. Explorer
/// already filters on the types in the manifest; this check also covers a
/// selection that mixes archives with other files.
pub const EXTENSIONS: &[&str] = &["zip", "rar", "7z", "tar", "gz", "tgz", "xz", "txz", "zst", "tzst", "bz2", "tbz2", "001"];

/// One item of the submenu.
pub struct Action {
    pub title: &'static str,
    /// Arguments before the archive path, the same as the classic menu verbs.
    pub args: &'static [&'static str],
}

pub const TITLE: &str = "SpaceZip";

pub const ACTIONS: [Action; 3] = [
    Action { title: "Hier uitpakken", args: &["--here", "--popup"] },
    Action { title: "Uitpakken naar map", args: &["--to-folder", "--popup"] },
    // No --yes: SpaceZip asks before anything of the archive is freed.
    Action { title: "Uitpakken en archief verwijderen", args: &["--to-folder", "--consume", "--popup"] },
];

static MODULE: AtomicIsize = AtomicIsize::new(0);

#[unsafe(no_mangle)]
extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0 as isize, Ordering::Relaxed);
    }
    BOOL(1)
}

/// Folder of this DLL (the install folder, which also holds `spacezip.exe`).
fn module_dir() -> Option<PathBuf> {
    let handle = MODULE.load(Ordering::Relaxed);
    if handle == 0 {
        return None;
    }
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetModuleFileNameW(Some(HMODULE(handle as *mut c_void)), &mut buf) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buf[..n]));
    path.parent().map(Path::to_path_buf)
}

/// The `spacezip.exe` that the menu items start.
pub fn exe_path() -> PathBuf {
    if let Some(p) = std::env::var_os(EXE_ENV) {
        return PathBuf::from(p);
    }
    module_dir().unwrap_or_default().join("spacezip.exe")
}

/// Whether the menu belongs to this file, judged by its extension.
pub fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// File system paths of the selected items; items without one are left out.
pub fn selected_paths(items: Option<&IShellItemArray>) -> Vec<PathBuf> {
    let Some(items) = items else { return Vec::new() };
    let count = unsafe { items.GetCount() }.unwrap_or(0);
    let mut out = Vec::new();
    for i in 0..count {
        let Ok(item) = (unsafe { items.GetItemAt(i) }) else { continue };
        let Ok(name) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else { continue };
        let path = unsafe { PathBuf::from(OsString::from_wide(name.as_wide())) };
        unsafe { CoTaskMemFree(Some(name.0 as *const c_void)) };
        out.push(path);
    }
    out
}

/// Arguments for one archive.
pub fn arguments(action: &Action, archive: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = action.args.iter().map(OsString::from).collect();
    args.push(archive.as_os_str().to_owned());
    args
}

fn launch(action: &Action, archives: &[PathBuf]) -> Result<()> {
    let exe = exe_path();
    for archive in archives.iter().filter(|p| supported(p)) {
        let args = arguments(action, archive);
        if let Some(log) = std::env::var_os(LOG_ENV) {
            let mut line = exe.display().to_string();
            for a in &args {
                line.push_str(" | ");
                line.push_str(&a.to_string_lossy());
            }
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
            writeln!(f, "{line}")?;
            continue;
        }
        // spacezip.exe is a console program; without a console window only
        // its popup shows.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new(&exe).args(&args).creation_flags(CREATE_NO_WINDOW).spawn()?;
    }
    Ok(())
}

/// For rundll32: `rundll32 "<dir>\spacezip_shell.dll",Run <arguments>` starts
/// spacezip.exe with those arguments without a console window. rundll32 is a
/// window program, so Windows opens no console for it either. "Apps en
/// onderdelen" uses this to show the uninstall window.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Run(_hwnd: *mut c_void, _inst: HINSTANCE, cmdline: windows_core::PCSTR, _show: i32) {
    let line = if cmdline.is_null() {
        String::new()
    } else {
        unsafe { String::from_utf8_lossy(cmdline.as_bytes()) }.trim().to_string()
    };
    let exe = exe_path();
    if let Some(log) = std::env::var_os(LOG_ENV) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(f, "{} | {line}", exe.display());
        }
        return;
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new(&exe).raw_arg(&line).creation_flags(CREATE_NO_WINDOW).spawn();
}

fn dup(s: &str) -> Result<PWSTR> {
    unsafe { SHStrDupW(&HSTRING::from(s)) }
}

fn icon() -> Result<PWSTR> {
    dup(&format!("{},0", exe_path().display()))
}

/// The top-level entry "SpaceZip", which opens the submenu.
#[implement(IExplorerCommand)]
pub struct RootCommand;

impl IExplorerCommand_Impl for RootCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        dup(TITLE)
    }
    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        icon()
    }
    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID_SPACEZIP)
    }
    fn GetState(&self, items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        // Only file names are looked at, so this is never slow.
        let any = selected_paths(items.as_ref()).iter().any(|p| supported(p));
        Ok(if any { ECS_ENABLED.0 as u32 } else { ECS_HIDDEN.0 as u32 })
    }
    fn Invoke(&self, _items: Ref<IShellItemArray>, _ctx: Ref<IBindCtx>) -> Result<()> {
        Ok(())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Ok(SubCommands { next: Cell::new(0) }.into())
    }
}

/// One item of the submenu, by its index in [`ACTIONS`].
#[implement(IExplorerCommand)]
pub struct SubCommand {
    index: usize,
}

impl IExplorerCommand_Impl for SubCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        dup(ACTIONS[self.index].title)
    }
    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }
    fn GetState(&self, _items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }
    fn Invoke(&self, items: Ref<IShellItemArray>, _ctx: Ref<IBindCtx>) -> Result<()> {
        launch(&ACTIONS[self.index], &selected_paths(items.as_ref()))
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumExplorerCommand)]
struct SubCommands {
    next: Cell<usize>,
}

impl IEnumExplorerCommand_Impl for SubCommands_Impl {
    fn Next(&self, celt: u32, out: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        let mut n = 0usize;
        while n < celt as usize && self.next.get() < ACTIONS.len() {
            let cmd: IExplorerCommand = SubCommand { index: self.next.get() }.into();
            unsafe { out.add(n).write(Some(cmd)) };
            self.next.set(self.next.get() + 1);
            n += 1;
        }
        if !fetched.is_null() {
            unsafe { fetched.write(n as u32) };
        }
        if n == celt as usize { S_OK } else { S_FALSE }
    }
    fn Skip(&self, celt: u32) -> Result<()> {
        self.next.set((self.next.get() + celt as usize).min(ACTIONS.len()));
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        self.next.set(0);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(SubCommands { next: Cell::new(self.next.get()) }.into())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<windows_core::IUnknown>,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> Result<()> {
        if !object.is_null() {
            unsafe { object.write(std::ptr::null_mut()) };
        }
        if outer.as_ref().is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let cmd: IExplorerCommand = RootCommand.into();
        unsafe { cmd.query(iid, object) }.ok()
    }
    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM entry point: the class factory for [`CLSID_SPACEZIP`].
///
/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    if object.is_null() || clsid.is_null() {
        return windows::Win32::Foundation::E_POINTER;
    }
    unsafe { object.write(std::ptr::null_mut()) };
    if unsafe { *clsid } != CLSID_SPACEZIP {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory.into();
    unsafe { factory.query(iid, object) }
}

/// COM entry point. The DLL stays loaded: it is small, and unloading while
/// Explorer still holds a menu object would crash Explorer.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
