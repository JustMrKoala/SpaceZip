//! The installer and uninstaller window, in the same style as the progress
//! popup (see [`crate::popup`]): a starfield, the SpaceZip planet, and a few
//! clear steps.
//!
//! Install: choose (context menu, PATH), install, done. Uninstall: confirm,
//! remove, done. The work runs on a worker thread, so the window keeps
//! drawing while Windows shows its UAC prompt for the certificate.

#![cfg(windows)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, ScreenToClient};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, HTCAPTION, HTCLIENT, IDC_ARROW,
    IDC_HAND, LoadCursorW, PostQuitMessage, SW_SHOW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    ShowWindow, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR,
    WM_SIZE, WM_TIMER,
};
use windows::core::w;

use crate::install::{self, Choices, Layout, ModernMenu};
use crate::popup::{
    Brushes, CYAN, DIM, Fonts, HEIGHT, Painter, ROSE, Star, VIOLET, WHITE, WIDTH, backdrop, brushes, button, fonts,
    mouse_pos, planet, rect, render_png, stars, with_alpha,
};

/// Install or uninstall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

/// What the window shows.
#[derive(Debug, Clone)]
pub enum Stage {
    /// Choices (install) or the question (uninstall).
    Choose,
    Working,
    /// Lines to show, each with whether it is a warning.
    Done(Vec<(String, bool)>),
    Failed(String),
}

/// Everything one frame needs.
#[derive(Debug, Clone)]
pub struct Screen {
    pub mode: Mode,
    pub stage: Stage,
    pub dir: String,
    pub version: &'static str,
    pub context_menu: bool,
    pub path: bool,
    /// Windows will ask to trust the certificate (install, Windows 11 menu).
    pub needs_uac: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Primary,
    Secondary,
    ToggleMenu,
    TogglePath,
}

fn buttons(s: &Screen) -> Vec<(Hit, &'static str, bool, D2D_RECT_F)> {
    let list: &[(Hit, &str, bool)] = match (&s.stage, s.mode) {
        (Stage::Choose, Mode::Install) => &[(Hit::Primary, "Installeren", true), (Hit::Secondary, "Annuleren", false)],
        (Stage::Choose, Mode::Uninstall) => &[(Hit::Primary, "Verwijderen", true), (Hit::Secondary, "Annuleren", false)],
        (Stage::Working, _) => &[],
        (Stage::Done(_), _) | (Stage::Failed(_), _) => &[(Hit::Primary, "Sluiten", true)],
    };
    let (w, h, gap, bottom) = (132.0, 34.0, 10.0, HEIGHT - 24.0);
    let mut right = WIDTH - 28.0;
    list.iter()
        .map(|&(b, label, primary)| {
            let r = rect(right - w, bottom - h, right, bottom);
            right -= w + gap;
            (b, label, primary, r)
        })
        .collect()
}

const ROW_MENU: f32 = 110.0;
const ROW_PATH: f32 = 160.0;

fn toggles(s: &Screen) -> Vec<(Hit, D2D_RECT_F)> {
    if s.mode == Mode::Install && matches!(s.stage, Stage::Choose) {
        vec![
            (Hit::ToggleMenu, rect(24.0, ROW_MENU - 4.0, 410.0, ROW_MENU + 40.0)),
            (Hit::TogglePath, rect(24.0, ROW_PATH - 4.0, 410.0, ROW_PATH + 40.0)),
        ]
    } else {
        Vec::new()
    }
}

fn hit(x: f32, y: f32, s: &Screen) -> Option<Hit> {
    let inside = |r: &D2D_RECT_F| x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    buttons(s)
        .into_iter()
        .find(|(_, _, _, r)| inside(r))
        .map(|(h, ..)| h)
        .or_else(|| toggles(s).into_iter().find(|(_, r)| inside(r)).map(|(h, _)| h))
}

fn checkbox(p: &Painter, y: f32, on: bool, hot: bool, title: &str, detail: &str) {
    use windows::core::Interface;
    let r = rect(28.0, y + 2.0, 48.0, y + 22.0);
    if on {
        p.round(r, 6.0, &p.b.bar.cast().unwrap());
        // A check mark from two strokes.
        let dark = p.color(crate::popup::rgba(0.05, 0.05, 0.14, 1.0));
        unsafe {
            p.rt.DrawLine(crate::popup::v2(33.0, y + 12.5), crate::popup::v2(36.5, y + 16.5), dark, 2.2, None);
            p.rt.DrawLine(crate::popup::v2(36.5, y + 16.5), crate::popup::v2(43.5, y + 7.5), dark, 2.2, None);
        }
    } else {
        p.round(r, 6.0, &p.color(with_alpha(WHITE, if hot { 0.22 } else { 0.12 })).cast().unwrap());
    }
    p.text(title, &p.f.body, rect(60.0, y, 380.0, y + 20.0), WHITE);
    p.text(detail, &p.f.small, rect(60.0, y + 21.0, 380.0, y + 38.0), DIM);
}

fn draw(p: &Painter, s: &Screen, t: f32, star_list: &[Star], hover: Option<Hit>) {
    let working = matches!(s.stage, Stage::Working);
    backdrop(p, t, star_list, working);
    planet(p, t, 470.0, 128.0, if s.mode == Mode::Uninstall && matches!(s.stage, Stage::Done(_)) { 0.0 } else { 46.0 });

    p.text("SPACEZIP", &p.f.label, rect(28.0, 22.0, 300.0, 38.0), with_alpha(CYAN, 0.9));
    let title = match s.mode {
        Mode::Install => "SpaceZip installeren",
        Mode::Uninstall => "SpaceZip verwijderen",
    };
    p.text(title, &p.f.title, rect(28.0, 38.0, 400.0, 66.0), WHITE);
    p.text(&format!("Versie {}, alleen voor jouw account", s.version), &p.f.small, rect(28.0, 68.0, 400.0, 86.0), DIM);

    match &s.stage {
        Stage::Choose => match s.mode {
            Mode::Install => {
                checkbox(
                    p,
                    ROW_MENU,
                    s.context_menu,
                    hover == Some(Hit::ToggleMenu),
                    "Rechtermuisklikmenu",
                    "Uitpakken vanuit Verkenner, ook in Windows 11",
                );
                checkbox(
                    p,
                    ROW_PATH,
                    s.path,
                    hover == Some(Hit::TogglePath),
                    "Toevoegen aan PATH",
                    "Zodat 'spacezip' in elke terminal werkt",
                );
                p.text(&format!("Map: {}", s.dir), &p.f.small, rect(28.0, 212.0, 410.0, 230.0), with_alpha(DIM, 0.8));
                if s.context_menu && s.needs_uac {
                    p.text(
                        "Windows vraagt een keer toestemming voor het SpaceZip-certificaat.",
                        &p.f.small,
                        rect(28.0, 232.0, 410.0, 250.0),
                        with_alpha(DIM, 0.8),
                    );
                }
            }
            Mode::Uninstall => {
                p.text(
                    "Dit haalt SpaceZip weg: het programma, het rechtermuisklikmenu, de regel in je PATH en de vermelding in Apps en onderdelen. Je uitgepakte bestanden blijven staan.",
                    &p.f.body_wrap,
                    rect(28.0, 108.0, 385.0, 200.0),
                    DIM,
                );
                p.text(&format!("Map: {}", s.dir), &p.f.small, rect(28.0, 212.0, 410.0, 230.0), with_alpha(DIM, 0.8));
            }
        },
        Stage::Working => {
            let what = match s.mode {
                Mode::Install => "Bezig met installeren",
                Mode::Uninstall => "Bezig met verwijderen",
            };
            p.text(what, &p.f.body, rect(28.0, 120.0, 410.0, 140.0), WHITE);
            if s.mode == Mode::Install && s.context_menu && s.needs_uac {
                p.text(
                    "Bevestig de vraag van Windows om het certificaat te vertrouwen.",
                    &p.f.small,
                    rect(28.0, 144.0, 410.0, 162.0),
                    DIM,
                );
            }
            // An endless bar: a glowing segment that sweeps across.
            use windows::core::Interface;
            let (l, r, top) = (28.0, WIDTH - 28.0, 196.0);
            p.round(rect(l, top, r, top + 8.0), 4.0, &p.color(with_alpha(WHITE, 0.10)).cast().unwrap());
            let w = 140.0;
            let x = l - w + ((t * 0.45).fract()) * (r - l + w);
            let (a, b) = (x.max(l), (x + w).min(r));
            if b > a {
                p.round(rect(a, top, b, top + 8.0), 4.0, &p.b.bar.cast().unwrap());
                p.circle(b, top + 4.0, 5.0, p.color(with_alpha(WHITE, 0.9)));
                p.circle(b, top + 4.0, 11.0, p.color(with_alpha(VIOLET, 0.25)));
            }
        }
        Stage::Done(lines) => {
            let big = match s.mode {
                Mode::Install => "Klaar",
                Mode::Uninstall => "Verwijderd",
            };
            p.text(big, &p.f.big, rect(26.0, 96.0, 420.0, 156.0), CYAN);
            for (i, (l, warn)) in lines.iter().take(4).enumerate() {
                let y = 160.0 + i as f32 * 21.0;
                p.text(l, &p.f.small, rect(28.0, y, 420.0, y + 19.0), if *warn { ROSE } else { WHITE });
            }
        }
        Stage::Failed(msg) => {
            p.text("Mislukt", &p.f.big, rect(26.0, 96.0, 420.0, 156.0), ROSE);
            p.text(msg, &p.f.body_wrap, rect(28.0, 158.0, 410.0, 246.0), with_alpha(WHITE, 0.9));
        }
    }

    for (h, label, primary, r) in buttons(s) {
        button(p, label, primary, hover == Some(h), r);
    }
}

/// Draws one frame into a PNG at twice the normal size (for the tests).
pub fn snapshot(screen: &Screen, t: f32, path: &std::path::Path) -> windows::core::Result<()> {
    render_png(path, |p| draw(p, screen, t, &stars(), None))
}

/// For tests: start right away with the default choices and close shortly
/// after the work is done.
pub const AUTO_ENV: &str = "SPACEZIP_SETUP_AUTO";

type Work = JoinHandle<Result<Vec<(String, bool)>, String>>;

struct Window {
    hwnd: HWND,
    d2d: ID2D1Factory,
    fonts: Fonts,
    target: Option<(ID2D1HwndRenderTarget, Brushes)>,
    screen: Arc<Mutex<Screen>>,
    layout: Layout,
    worker: Option<Work>,
    clock: Instant,
    stars: Vec<Star>,
    hover: Option<Hit>,
    tracking: bool,
    /// Whether the work finished without error (for the exit code).
    ok: bool,
}

fn install_lines(layout: &Layout, choices: Choices, done: install::Installed) -> Vec<(String, bool)> {
    let mut lines = vec![(format!("Geïnstalleerd in {}", layout.install_dir.display()), false)];
    match done.modern_menu {
        ModernMenu::NotChosen => {}
        ModernMenu::Registered => lines.push(("Rechtermuisklik op een archief en kies SpaceZip.".into(), false)),
        ModernMenu::NotInBuild | ModernMenu::FilesOnly => {
            lines.push(("Menu toegevoegd, onder 'Meer opties weergeven'.".into(), false))
        }
        ModernMenu::Declined => lines.push((
            "Geen toestemming: het menu staat alleen onder 'Meer opties weergeven'.".into(),
            true,
        )),
        ModernMenu::Failed(e) => lines.push((format!("Windows 11-menu lukte niet: {e}"), true)),
    }
    if choices.path {
        lines.push(("Open een nieuwe terminal om 'spacezip' te gebruiken.".into(), false));
    }
    lines
}

impl Window {
    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) as f32 / 96.0 }
    }

    fn start(&mut self) {
        let (mode, choices) = {
            let mut s = self.screen.lock().unwrap();
            s.stage = Stage::Working;
            (s.mode, Choices { path: s.path, context_menu: s.context_menu })
        };
        let layout = self.layout.clone();
        self.worker = Some(std::thread::spawn(move || match mode {
            Mode::Install => {
                let source = std::env::current_exe().map_err(|e| e.to_string())?;
                install::install(&layout, &source, choices)
                    .map(|done| install_lines(&layout, choices, done))
                    .map_err(|e| format!("{e}. Opnieuw proberen kan veilig."))
            }
            Mode::Uninstall => {
                let running = std::env::current_exe().unwrap_or_default();
                install::uninstall(&layout, &running)
                    .map(|r| {
                        let mut lines = vec![("SpaceZip is van deze computer gehaald.".to_string(), false)];
                        if r.exe_deleted_later {
                            lines.push(("De laatste bestanden verdwijnen zodra dit venster sluit.".into(), false));
                        }
                        lines
                    })
                    .map_err(|e| e.to_string())
            }
        }));
    }

    fn poll(&mut self) {
        if !self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            return;
        }
        let result = self.worker.take().unwrap().join().unwrap_or_else(|_| Err("interne fout".into()));
        self.ok = result.is_ok();
        self.screen.lock().unwrap().stage = match result {
            Ok(lines) => Stage::Done(lines),
            Err(e) => Stage::Failed(e),
        };
        if std::env::var_os(AUTO_ENV).is_some() {
            unsafe { SetTimer(Some(self.hwnd), 2, 300, None) };
        }
    }

    fn click(&mut self, h: Hit) {
        let stage = self.screen.lock().unwrap().stage.clone();
        match (h, stage) {
            (Hit::ToggleMenu, Stage::Choose) => {
                let mut s = self.screen.lock().unwrap();
                s.context_menu = !s.context_menu;
            }
            (Hit::TogglePath, Stage::Choose) => {
                let mut s = self.screen.lock().unwrap();
                s.path = !s.path;
            }
            (Hit::Primary, Stage::Choose) => self.start(),
            (Hit::Secondary, Stage::Choose) | (Hit::Primary, Stage::Done(_)) | (Hit::Primary, Stage::Failed(_)) => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }

    fn paint(&mut self) -> windows::core::Result<()> {
        if self.target.is_none() {
            let mut rc = RECT::default();
            unsafe { GetClientRect(self.hwnd, &mut rc)? };
            let dpi = self.scale() * 96.0;
            let props = D2D1_RENDER_TARGET_PROPERTIES { dpiX: dpi, dpiY: dpi, ..Default::default() };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: rc.right as u32, height: rc.bottom as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = unsafe { self.d2d.CreateHwndRenderTarget(&props, &hwnd_props)? };
            let b = brushes(&rt)?;
            self.target = Some((rt, b));
        }
        let screen = self.screen.lock().unwrap().clone();
        let t = self.clock.elapsed().as_secs_f32();
        let (rt, b) = self.target.as_ref().unwrap();
        unsafe { rt.BeginDraw() };
        draw(&Painter { rt, b, f: &self.fonts }, &screen, t, &self.stars, self.hover);
        if unsafe { rt.EndDraw(None, None) }.is_err() {
            self.target = None;
        }
        Ok(())
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Window;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let win = unsafe { &mut *ptr };
    match msg {
        WM_TIMER if wparam.0 == 2 => {
            unsafe { DestroyWindow(hwnd).ok() };
            LRESULT(0)
        }
        WM_TIMER => {
            win.poll();
            unsafe { InvalidateRect(Some(hwnd), None, false).ok().ok() };
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps) };
            let _ = win.paint();
            unsafe { EndPaint(hwnd, &ps).ok().ok() };
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some((rt, _)) = &win.target {
                let size = D2D_SIZE_U { width: (lparam.0 & 0xffff) as u32, height: ((lparam.0 >> 16) & 0xffff) as u32 };
                unsafe { rt.Resize(&size).ok() };
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT { x: (lparam.0 & 0xffff) as i16 as i32, y: ((lparam.0 >> 16) & 0xffff) as i16 as i32 };
            unsafe { ScreenToClient(hwnd, &mut pt).ok().ok() };
            let s = win.scale();
            let screen = win.screen.lock().unwrap().clone();
            if hit(pt.x as f32 / s, pt.y as f32 / s, &screen).is_some() {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTCAPTION as isize)
            }
        }
        WM_SETCURSOR => {
            let cursor = if win.hover.is_some() { IDC_HAND } else { IDC_ARROW };
            unsafe { SetCursor(LoadCursorW(None, cursor).ok()) };
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_pos(lparam, win.scale());
            let screen = win.screen.lock().unwrap().clone();
            win.hover = hit(x, y, &screen);
            if !win.tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme).ok() };
                win.tracking = true;
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            win.hover = None;
            win.tracking = false;
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse_pos(lparam, win.scale());
            let screen = win.screen.lock().unwrap().clone();
            if let Some(h) = hit(x, y, &screen) {
                win.click(h);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let key = wparam.0 as u16;
            if key == VK_RETURN.0 {
                win.click(Hit::Primary);
            } else if key == VK_ESCAPE.0 {
                let stage = win.screen.lock().unwrap().stage.clone();
                match stage {
                    Stage::Choose => win.click(Hit::Secondary),
                    Stage::Done(_) | Stage::Failed(_) => win.click(Hit::Primary),
                    Stage::Working => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Not while working: an install or removal halfway helps no one.
            if !matches!(win.screen.lock().unwrap().stage, Stage::Working) {
                unsafe { DestroyWindow(hwnd).ok() };
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Shows the installer or uninstaller. Returns whether the work was done
/// without error (false also when cancelled).
pub fn run(mode: Mode, dir: Option<PathBuf>) -> windows::core::Result<bool> {
    let layout = Layout::from_env(dir).map_err(|e| windows::core::Error::new(windows::core::HRESULT(-1), e))?;
    let needs_uac = layout.package && crate::package::available() && !crate::package::cert_trusted();
    let title = match mode {
        Mode::Install => "SpaceZip installeren",
        Mode::Uninstall => "SpaceZip verwijderen",
    };
    let hwnd = crate::popup::create_window(w!("SpaceZipSetup"), title, wndproc)?;
    let screen = Screen {
        mode,
        stage: Stage::Choose,
        dir: layout.install_dir.display().to_string(),
        version: env!("CARGO_PKG_VERSION"),
        context_menu: true,
        path: true,
        needs_uac,
    };
    unsafe {
        let win = Box::new(Window {
            hwnd,
            d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
            fonts: fonts(&DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?)?,
            target: None,
            screen: Arc::new(Mutex::new(screen)),
            layout,
            worker: None,
            clock: Instant::now(),
            stars: stars(),
            hover: None,
            tracking: false,
            ok: false,
        });
        let ptr = Box::into_raw(win);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        SetTimer(Some(hwnd), 1, 16, None);
        if std::env::var_os(AUTO_ENV).is_some() {
            (*ptr).start();
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        crate::popup::message_loop();
        let mut win = Box::from_raw(ptr);
        if let Some(w) = win.worker.take() {
            win.ok = w.join().is_ok_and(|r| r.is_ok());
        }
        Ok(win.ok)
    }
}
