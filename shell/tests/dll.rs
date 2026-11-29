//! Loads the built DLL the way Explorer does (LoadLibrary, DllGetClassObject,
//! IClassFactory) and drives the menu objects with real shell items.
//! Nothing is registered: COM is never asked to find the class.

#![cfg(windows)]

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED, IClassFactory,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ECS_ENABLED, ECS_HIDDEN, IExplorerCommand, IShellItemArray, SHCreateShellItemArrayFromIDLists,
    SHParseDisplayName,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PWSTR, s};

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

fn dll_path() -> PathBuf {
    // target/<profile>/deps/dll-xxxx.exe -> target/<profile>/spacezip_shell.dll
    let exe = std::env::current_exe().unwrap();
    exe.parent().unwrap().parent().unwrap().join("spacezip_shell.dll")
}

fn root_command() -> IExplorerCommand {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let module: HMODULE = LoadLibraryW(&HSTRING::from(dll_path().as_os_str())).expect("DLL laden");
        let proc = GetProcAddress(module, s!("DllGetClassObject")).expect("DllGetClassObject");
        let get: GetClassObject = std::mem::transmute(proc);
        let mut factory: *mut c_void = std::ptr::null_mut();
        get(&spacezip_shell::CLSID_SPACEZIP, &IClassFactory::IID, &mut factory).ok().unwrap();
        let factory = IClassFactory::from_raw(factory);
        factory.CreateInstance::<Option<&windows::core::IUnknown>, IExplorerCommand>(None).unwrap()
    }
}

fn take(p: PWSTR) -> String {
    let s = unsafe { p.to_string().unwrap() };
    unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
    s
}

fn items(paths: &[&Path]) -> IShellItemArray {
    let mut pidls: Vec<*const ITEMIDLIST> = Vec::new();
    for p in paths {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut pidl, 0, None) }.unwrap();
        pidls.push(pidl);
    }
    unsafe { SHCreateShellItemArrayFromIDLists(&pidls) }.unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("spacezip-shell-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sub_commands(root: &IExplorerCommand) -> Vec<IExplorerCommand> {
    let e = unsafe { root.EnumSubCommands() }.unwrap();
    let mut out = Vec::new();
    loop {
        let mut one = [None];
        let mut fetched = 0u32;
        let _ = unsafe { e.Next(&mut one, Some(&mut fetched)) };
        if fetched == 0 {
            break;
        }
        out.push(one[0].take().unwrap());
    }
    out
}

#[test]
fn menu_shows_for_archives_only() {
    let dir = scratch("state");
    let zip = dir.join("a.ZIP");
    let txt = dir.join("b.txt");
    std::fs::write(&zip, b"x").unwrap();
    std::fs::write(&txt, b"x").unwrap();
    let root = root_command();
    assert_eq!(take(unsafe { root.GetTitle(None) }.unwrap()), "SpaceZip");
    let state = |paths: &[&Path]| unsafe { root.GetState(&items(paths), false.into()) }.unwrap();
    assert_eq!(state(&[&txt]), ECS_HIDDEN.0 as u32);
    assert_eq!(state(&[&zip]), ECS_ENABLED.0 as u32);
    assert_eq!(state(&[&txt, &zip]), ECS_ENABLED.0 as u32);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn submenu_starts_spacezip_per_archive() {
    let dir = scratch("invoke");
    let rar = dir.join("met spatie.rar");
    let zip = dir.join("twee.zip");
    let txt = dir.join("niet.txt");
    for p in [&rar, &zip, &txt] {
        std::fs::write(p, b"x").unwrap();
    }
    let log = dir.join("log.txt");
    // The DLL runs in this process, so it sees these variables.
    unsafe {
        std::env::set_var(spacezip_shell::LOG_ENV, &log);
        std::env::set_var(spacezip_shell::EXE_ENV, r"C:\nep\spacezip.exe");
    }
    let root = root_command();
    let subs = sub_commands(&root);
    let titles: Vec<String> = subs.iter().map(|c| take(unsafe { c.GetTitle(None) }.unwrap())).collect();
    assert_eq!(titles, ["Hier uitpakken", "Uitpakken naar map", "Uitpakken en archief verwijderen"]);

    let selection = items(&[&rar, &txt, &zip]);
    unsafe { subs[2].Invoke(&selection, None) }.unwrap();
    let lines = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = lines.lines().collect();
    let expect = |p: &Path| {
        format!(r"C:\nep\spacezip.exe | --to-folder | --consume | --popup | {}", p.display())
    };
    assert_eq!(lines, [expect(&rar), expect(&zip)]);

    // What "Apps en onderdelen" runs: rundll32 spacezip_shell.dll,Run uninstall --gui.
    type Run = unsafe extern "system" fn(*mut c_void, HMODULE, windows::core::PCSTR, i32);
    unsafe {
        let module = LoadLibraryW(&HSTRING::from(dll_path().as_os_str())).unwrap();
        let run: Run = std::mem::transmute(GetProcAddress(module, s!("Run")).expect("Run"));
        run(std::ptr::null_mut(), module, s!("uninstall --gui"), 1);
    }
    let lines = std::fs::read_to_string(&log).unwrap();
    assert_eq!(lines.lines().last(), Some(r"C:\nep\spacezip.exe | uninstall --gui"));
    let _ = std::fs::remove_dir_all(&dir);
}
