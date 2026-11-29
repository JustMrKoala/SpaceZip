//! A small space themed window that shows an extraction from the context menu.
//!
//! Drawn with Direct2D and DirectWrite: a starfield, a glowing progress bar,
//! and on the right a planet that stands for the archive. With `--consume` the
//! planet shrinks as the archive is freed.
//!
//! The window has four phases. [`Phase::Confirm`] asks before an archive is
//! consumed, [`Phase::Running`] shows progress while a worker thread extracts,
//! and [`Phase::Done`] or [`Phase::Failed`] shows the outcome. The window can
//! not be closed while extracting: stopping halfway would leave a consumed
//! archive half gone.
//!
//! [`snapshot`] draws one frame into a PNG, which the tests use.

#![cfg(windows)]

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory,
    ID2D1HwndRenderTarget, ID2D1LinearGradientBrush, ID2D1RadialGradientBrush,
    ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_FONT_WEIGHT_SEMI_LIGHT, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW, HTCAPTION, HTCLIENT, IDC_ARROW,
    IDC_HAND, LoadCursorW, LoadIconW, MSG, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR,
    WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows::core::{HSTRING, PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Error, Options, Progress, Report, extract_live};

/// When set to a number of milliseconds, the window closes by itself that long
/// after the extraction finished (for tests).
pub const AUTOCLOSE_ENV: &str = "SPACEZIP_POPUP_AUTOCLOSE";

/// Size of the window in DIPs (1/96 inch).
pub const WIDTH: f32 = 560.0;
pub const HEIGHT: f32 = 310.0;

/// What one run should do.
pub struct Job {
    pub archive: PathBuf,
    pub dest: PathBuf,
    pub opts: Options,
    /// Ask before starting (for `--consume` without `--yes`).
    pub confirm: bool,
}

/// What the window shows.
#[derive(Debug, Clone)]
pub enum Phase {
    Confirm,
    Running,
    Done(Summary),
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub files: usize,
    pub written: u64,
    pub peak: u64,
    pub naive_peak: u64,
    pub archive_deleted: bool,
    pub problems: Vec<String>,
    /// Entries an earlier, interrupted run had already extracted.
    pub resumed: usize,
}

/// Everything one frame needs.
#[derive(Debug, Clone)]
pub struct View {
    pub archive_name: String,
    pub dest: String,
    pub consume: bool,
    pub phase: Phase,
    pub done: usize,
    pub total: usize,
    pub written: u64,
    pub total_bytes: u64,
    pub archive_len: u64,
    pub allocated: u64,
    pub current: String,
    /// Seconds since extracting started (for speed and time left).
    pub elapsed: f32,
}

impl View {
    pub fn new(archive: &Path, dest: &Path, consume: bool, confirm: bool) -> View {
        let archive_len = std::fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
        View {
            archive_name: archive
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| archive.display().to_string()),
            dest: dest.display().to_string(),
            consume,
            phase: if confirm { Phase::Confirm } else { Phase::Running },
            done: 0,
            total: 0,
            written: 0,
            total_bytes: 0,
            archive_len,
            allocated: archive_len,
            current: String::new(),
            elapsed: 0.0,
        }
    }

    /// Progress from 0 to 1.
    fn fraction(&self) -> f32 {
        match self.phase {
            Phase::Done(_) => 1.0,
            _ if self.total_bytes > 0 => (self.written as f64 / self.total_bytes as f64) as f32,
            _ if self.total > 0 => self.done as f32 / self.total as f32,
            _ => 0.0,
        }
    }

    /// Size of the archive planet, from 0 to 1.
    fn planet_scale(&self) -> f32 {
        if !self.consume || self.archive_len == 0 {
            return 1.0;
        }
        if let Phase::Done(s) = &self.phase {
            if s.archive_deleted {
                return 0.0;
            }
        }
        // By area, so the planet shrinks the way the archive does.
        ((self.allocated as f64 / self.archive_len as f64).clamp(0.0, 1.0) as f32).sqrt()
    }
}

/// Sizes in the Dutch way: "1,5 GB".
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[u]).replace('.', ",") }
}

fn duration(secs: f32) -> String {
    let s = secs.round() as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} u {} min", s / 3600, (s % 3600) / 60)
    }
}

// Colours.
pub(crate) const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}
pub(crate) const WHITE: D2D1_COLOR_F = rgba(0.96, 0.97, 1.0, 1.0);
pub(crate) const DIM: D2D1_COLOR_F = rgba(0.62, 0.66, 0.84, 1.0);
pub(crate) const CYAN: D2D1_COLOR_F = rgba(0.36, 0.88, 1.0, 1.0);
pub(crate) const VIOLET: D2D1_COLOR_F = rgba(0.66, 0.42, 1.0, 1.0);
pub(crate) const ORANGE: D2D1_COLOR_F = rgba(1.0, 0.77, 0.36, 1.0);
pub(crate) const ROSE: D2D1_COLOR_F = rgba(1.0, 0.48, 0.58, 1.0);

pub(crate) fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a, ..c }
}

pub(crate) fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub(crate) fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// Buttons, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Start,
    Cancel,
    OpenFolder,
    Close,
}

/// The buttons of a phase: (button, label, primary, rectangle), right to left.
fn buttons(phase: &Phase) -> Vec<(Button, &'static str, bool, D2D_RECT_F)> {
    let list: &[(Button, &str, bool)] = match phase {
        Phase::Confirm => &[(Button::Start, "Start", true), (Button::Cancel, "Annuleren", false)],
        Phase::Running => &[],
        Phase::Done(_) => &[(Button::Close, "Sluiten", false), (Button::OpenFolder, "Map openen", true)],
        Phase::Failed(_) => &[(Button::Close, "Sluiten", true)],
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

fn hit(x: f32, y: f32, phase: &Phase) -> Option<Button> {
    buttons(phase)
        .into_iter()
        .find(|(_, _, _, r)| x >= r.left && x <= r.right && y >= r.top && y <= r.bottom)
        .map(|(b, ..)| b)
}

pub(crate) struct Star {
    x: f32,
    y: f32,
    r: f32,
    speed: f32,
    phase: f32,
}

pub(crate) fn stars() -> Vec<Star> {
    // A fixed sequence, so every window (and every snapshot) looks the same.
    let mut seed: u32 = 0x5eed_2a7c;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % 10_000) as f32 / 10_000.0
    };
    (0..140)
        .map(|_| {
            let r = 0.4 + next().powi(3) * 1.5;
            Star { x: next() * WIDTH, y: next() * HEIGHT, r, speed: 3.0 + r * 7.0, phase: next() * 6.28 }
        })
        .collect()
}

/// Device dependent drawing resources.
pub(crate) struct Brushes {
    pub(crate) solid: ID2D1SolidColorBrush,
    pub(crate) sky: ID2D1LinearGradientBrush,
    pub(crate) nebula_violet: ID2D1RadialGradientBrush,
    pub(crate) nebula_blue: ID2D1RadialGradientBrush,
    pub(crate) bar: ID2D1LinearGradientBrush,
    pub(crate) planet: ID2D1RadialGradientBrush,
    pub(crate) glow: ID2D1RadialGradientBrush,
}

pub(crate) struct Fonts {
    pub(crate) label: IDWriteTextFormat,
    pub(crate) title: IDWriteTextFormat,
    pub(crate) body: IDWriteTextFormat,
    pub(crate) body_wrap: IDWriteTextFormat,
    pub(crate) small: IDWriteTextFormat,
    pub(crate) big: IDWriteTextFormat,
    pub(crate) button: IDWriteTextFormat,
}

fn font(dw: &IDWriteFactory, family: &str, weight: DWRITE_FONT_WEIGHT, size: f32, wrap: bool) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let f = dw.CreateTextFormat(
            &HSTRING::from(family),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("nl-nl"),
        )?;
        if !wrap {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let sign = dw.CreateEllipsisTrimmingSign(&f)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            f.SetTrimming(&trimming, &sign)?;
        }
        Ok(f)
    }
}

pub(crate) fn fonts(dw: &IDWriteFactory) -> windows::core::Result<Fonts> {
    // Segoe UI Variable exists on Windows 11; DirectWrite falls back to Segoe UI.
    let display = "Segoe UI Variable Display";
    let text = "Segoe UI Variable Text";
    let button = font(dw, text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0, false)?;
    unsafe {
        button.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        button.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    }
    Ok(Fonts {
        label: font(dw, text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.0, false)?,
        title: font(dw, display, DWRITE_FONT_WEIGHT_SEMI_BOLD, 20.0, false)?,
        body: font(dw, text, DWRITE_FONT_WEIGHT_NORMAL, 13.0, false)?,
        body_wrap: font(dw, text, DWRITE_FONT_WEIGHT_NORMAL, 13.0, true)?,
        small: font(dw, text, DWRITE_FONT_WEIGHT_NORMAL, 11.5, false)?,
        big: font(dw, display, DWRITE_FONT_WEIGHT_SEMI_LIGHT, 44.0, false)?,
        button,
    })
}

fn stops(rt: &ID2D1RenderTarget, s: &[(f32, D2D1_COLOR_F)]) -> windows::core::Result<windows::Win32::Graphics::Direct2D::ID2D1GradientStopCollection> {
    let list: Vec<D2D1_GRADIENT_STOP> = s.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
    unsafe { rt.CreateGradientStopCollection(&list, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }
}

fn linear(rt: &ID2D1RenderTarget, s: &[(f32, D2D1_COLOR_F)], a: Vector2, b: Vector2) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: a, endPoint: b };
    unsafe { rt.CreateLinearGradientBrush(&props, None, &stops(rt, s)?) }
}

fn radial(rt: &ID2D1RenderTarget, s: &[(f32, D2D1_COLOR_F)], c: Vector2, r: f32) -> windows::core::Result<ID2D1RadialGradientBrush> {
    let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
        center: c,
        gradientOriginOffset: v2(0.0, 0.0),
        radiusX: r,
        radiusY: r,
    };
    unsafe { rt.CreateRadialGradientBrush(&props, None, &stops(rt, s)?) }
}

pub(crate) fn brushes(rt: &ID2D1RenderTarget) -> windows::core::Result<Brushes> {
    let clear = rgba(0.0, 0.0, 0.0, 0.0);
    Ok(Brushes {
        solid: unsafe { rt.CreateSolidColorBrush(&WHITE, None)? },
        sky: linear(
            rt,
            &[(0.0, rgba(0.04, 0.04, 0.12, 1.0)), (1.0, rgba(0.10, 0.06, 0.20, 1.0))],
            v2(0.0, 0.0),
            v2(0.0, HEIGHT),
        )?,
        nebula_violet: radial(rt, &[(0.0, rgba(0.50, 0.22, 0.80, 0.34)), (1.0, clear)], v2(110.0, 280.0), 280.0)?,
        nebula_blue: radial(rt, &[(0.0, rgba(0.16, 0.36, 0.85, 0.30)), (1.0, clear)], v2(480.0, 30.0), 240.0)?,
        bar: linear(rt, &[(0.0, CYAN), (1.0, VIOLET)], v2(28.0, 0.0), v2(WIDTH - 28.0, 0.0))?,
        planet: radial(
            rt,
            &[(0.0, rgba(0.62, 0.95, 1.0, 1.0)), (0.55, rgba(0.18, 0.62, 0.86, 1.0)), (1.0, rgba(0.08, 0.20, 0.45, 1.0))],
            v2(0.0, 0.0),
            1.0,
        )?,
        glow: radial(rt, &[(0.0, rgba(0.36, 0.88, 1.0, 0.45)), (1.0, clear)], v2(0.0, 0.0), 1.0)?,
    })
}

pub(crate) struct Painter<'a> {
    pub(crate) rt: &'a ID2D1RenderTarget,
    pub(crate) b: &'a Brushes,
    pub(crate) f: &'a Fonts,
}

impl Painter<'_> {
    pub(crate) fn color(&self, c: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        unsafe { self.b.solid.SetColor(&c) };
        &self.b.solid
    }

    pub(crate) fn text(&self, s: &str, font: &IDWriteTextFormat, r: D2D_RECT_F, c: D2D1_COLOR_F) {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let brush = self.color(c);
        unsafe {
            self.rt.DrawText(&wide, font, &r, brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL)
        };
    }

    pub(crate) fn round(&self, r: D2D_RECT_F, radius: f32, brush: &windows::Win32::Graphics::Direct2D::ID2D1Brush) {
        let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
        unsafe { self.rt.FillRoundedRectangle(&rr, brush) };
    }

    pub(crate) fn circle(&self, x: f32, y: f32, r: f32, brush: &windows::Win32::Graphics::Direct2D::ID2D1Brush) {
        let e = D2D1_ELLIPSE { point: v2(x, y), radiusX: r, radiusY: r };
        unsafe { self.rt.FillEllipse(&e, brush) };
    }
}

/// Sky, nebulae and stars. With `warp` the stars streak past faster.
pub(crate) fn backdrop(p: &Painter, t: f32, star_list: &[Star], warp: bool) {
    let rt = p.rt;
    let b = p.b;
    unsafe {
        rt.SetTransform(&Matrix3x2::identity());
        rt.Clear(Some(&rgba(0.04, 0.04, 0.12, 1.0)));
        let all = rect(0.0, 0.0, WIDTH, HEIGHT);
        rt.FillRectangle(&all, &b.sky);
        rt.FillRectangle(&all, &b.nebula_violet);
        rt.FillRectangle(&all, &b.nebula_blue);
    }

    // Stars drift left, faster while busy.
    let running = warp;
    let warp = if running { 5.0 } else { 1.0 };
    for s in star_list {
        let x = (s.x - s.speed * warp * t).rem_euclid(WIDTH + 4.0) - 2.0;
        let twinkle = 0.55 + 0.45 * (t * 1.7 + s.phase).sin();
        let c = with_alpha(WHITE, (0.35 + s.r * 0.4).min(1.0) * twinkle);
        if running && s.r > 0.9 {
            // A short streak behind the brighter stars.
            let len = s.speed * 0.9;
            unsafe { rt.DrawLine(v2(x, s.y), v2(x + len, s.y), p.color(with_alpha(c, 0.35)), s.r, None) };
        }
        p.circle(x, s.y, s.r, p.color(c));
    }

}

/// The SpaceZip planet with its ring, bobbing gently; returns its centre.
pub(crate) fn planet(p: &Painter, t: f32, px: f32, py: f32, pr: f32) -> (f32, f32) {
    use windows::core::Interface;
    let rt = p.rt;
    let b = p.b;
    let bob = (t * 0.8).sin() * 3.0;
    if pr > 0.5 {
        unsafe {
            b.glow.SetCenter(v2(px, py + bob));
            b.glow.SetRadiusX(pr * 2.1);
            b.glow.SetRadiusY(pr * 2.1);
        }
        p.circle(px, py + bob, pr * 2.1, &b.glow.cast().unwrap());
        // Half of a tilted ellipse: the back half before the planet, the
        // front half (the lower one) after it.
        let ring = |front: bool| unsafe {
            let tilt = (-16.0f32).to_radians();
            let (rx, ry) = (pr * 1.75, pr * 0.42);
            let start = if front { 0.0 } else { std::f32::consts::PI };
            let pts: Vec<Vector2> = (0..=48)
                .map(|i| {
                    let a = start + std::f32::consts::PI * i as f32 / 48.0;
                    let (x, y) = (rx * a.cos(), ry * a.sin());
                    v2(px + x * tilt.cos() - y * tilt.sin(), py + bob + x * tilt.sin() + y * tilt.cos())
                })
                .collect();
            let Ok(factory) = rt.GetFactory() else { return };
            let Ok(path) = factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_err() {
                return;
            }
            let c = if front { ORANGE } else { with_alpha(ORANGE, 0.75) };
            rt.DrawGeometry(&path, p.color(c), (pr * 0.11).max(1.0), None);
        };
        ring(false);
        unsafe {
            b.planet.SetCenter(v2(px, py + bob));
            b.planet.SetGradientOriginOffset(v2(-pr * 0.35, -pr * 0.35));
            b.planet.SetRadiusX(pr);
            b.planet.SetRadiusY(pr);
        }
        p.circle(px, py + bob, pr, &b.planet.cast().unwrap());
        // Zipper teeth down the middle.
        let teeth = 7;
        for i in 0..teeth {
            let ty = py + bob - pr * 0.72 + i as f32 * pr * 1.44 / (teeth - 1) as f32;
            let off = if i % 2 == 0 { -pr * 0.07 } else { pr * 0.07 };
            let tw = pr * 0.14;
            p.round(rect(px + off - tw / 2.0, ty - tw * 0.4, px + off + tw / 2.0, ty + tw * 0.4), tw * 0.2, &p.color(with_alpha(WHITE, 0.85)).cast().unwrap());
        }
        ring(true);
    }
    (px, py + bob)
}

/// Draws one frame. `t` is the animation time in seconds.
fn draw(p: &Painter, v: &View, t: f32, star_list: &[Star], hover: Option<Button>) {
    use windows::core::Interface;
    let rt = p.rt;
    let b = p.b;
    let running = matches!(v.phase, Phase::Running);
    backdrop(p, t, star_list, running);
    let (px, py) = (470.0, 128.0);
    let (_, cy) = planet(p, t, px, py, 46.0 * v.planet_scale());
    let bob = cy - py;
    // Sparks flying from the planet to the left while extracting.
    if running {
        for i in 0..16 {
            let ph = (t * 0.55 + i as f32 / 16.0).fract();
            let x = px - 30.0 - ph * 320.0;
            let y = py + bob + ((i * 37 % 11) as f32 - 5.0) * 5.0 * ph + (t * 3.0 + i as f32).sin() * 3.0;
            let a = (ph * std::f32::consts::PI).sin() * 0.55;
            let c = if i % 3 == 0 { VIOLET } else { CYAN };
            p.circle(x, y, 1.6, p.color(with_alpha(c, a)));
        }
    }

    // Header.
    p.text("SPACEZIP", &p.f.label, rect(28.0, 22.0, 300.0, 38.0), with_alpha(CYAN, 0.9));
    p.text(&v.archive_name, &p.f.title, rect(28.0, 38.0, 390.0, 66.0), WHITE);
    let sub = if v.consume {
        format!("Uitpakken en opruimen naar {}", v.dest)
    } else {
        format!("Uitpakken naar {}", v.dest)
    };
    p.text(&sub, &p.f.small, rect(28.0, 68.0, 390.0, 86.0), DIM);

    let bar_top = 196.0;
    let progress_bar = |frac: f32| {
        let (l, r) = (28.0, WIDTH - 28.0);
        p.round(rect(l, bar_top, r, bar_top + 8.0), 4.0, &p.color(with_alpha(WHITE, 0.10)).cast().unwrap());
        let fx = l + (r - l) * frac.clamp(0.0, 1.0);
        if fx > l + 1.0 {
            // Glow, then the bar itself.
            p.round(rect(l - 2.0, bar_top - 3.0, fx + 2.0, bar_top + 11.0), 7.0, &p.color(with_alpha(VIOLET, 0.18)).cast().unwrap());
            p.round(rect(l, bar_top, fx, bar_top + 8.0), 4.0, &b.bar.cast().unwrap());
            // A shimmer that runs along the filled part.
            let sx = l + ((t * 0.7).fract()) * (fx - l);
            p.circle(sx, bar_top + 4.0, 3.0, p.color(with_alpha(WHITE, 0.35)));
            p.circle(fx, bar_top + 4.0, 5.5, p.color(with_alpha(WHITE, 0.9)));
            p.circle(fx, bar_top + 4.0, 11.0, p.color(with_alpha(CYAN, 0.18)));
        }
    };

    match &v.phase {
        Phase::Confirm => {
            p.text("Archief opruimen tijdens het uitpakken?", &p.f.body, rect(28.0, 108.0, 400.0, 128.0), WHITE);
            p.text(
                "SpaceZip geeft het archief stukje bij stukje vrij zodra de bestanden veilig op schijf staan, en verwijdert het daarna. Gaat het halverwege mis, dan is een deel van het archief al weg.",
                &p.f.body_wrap,
                rect(28.0, 134.0, 400.0, 230.0),
                DIM,
            );
        }
        Phase::Running => {
            let frac = v.fraction();
            p.text(&format!("{:.0}%", (frac * 100.0).floor()), &p.f.big, rect(26.0, 96.0, 170.0, 156.0), WHITE);
            let speed = if v.elapsed > 0.5 { v.written as f32 / v.elapsed } else { 0.0 };
            let line1 = format!("{} van {}", human(v.written), human(v.total_bytes));
            let line2 = format!("{} van {} bestanden", v.done, v.total);
            let mut line3 = String::new();
            if speed > 0.0 {
                line3 = format!("{}/s", human(speed as u64));
                if v.elapsed > 2.0 && v.total_bytes > v.written {
                    let left = (v.total_bytes - v.written) as f32 / speed;
                    line3.push_str(&format!(", nog ongeveer {}", duration(left)));
                }
            }
            p.text(&line1, &p.f.body, rect(168.0, 104.0, 400.0, 122.0), WHITE);
            p.text(&line2, &p.f.small, rect(168.0, 126.0, 410.0, 142.0), DIM);
            p.text(&line3, &p.f.small, rect(168.0, 144.0, 410.0, 160.0), DIM);
            progress_bar(frac);
            p.text(&v.current, &p.f.small, rect(28.0, 212.0, WIDTH - 28.0, 230.0), DIM);
            if v.consume {
                let line = format!("Archief op schijf: {} van {}", human(v.allocated), human(v.archive_len));
                p.text(&line, &p.f.small, rect(28.0, 250.0, WIDTH - 28.0, 268.0), with_alpha(ORANGE, 0.95));
            } else {
                p.text("Het venster sluit niet tijdens het uitpakken.", &p.f.small, rect(28.0, 250.0, WIDTH - 28.0, 268.0), with_alpha(DIM, 0.7));
            }
        }
        Phase::Done(s) => {
            p.text("Klaar", &p.f.big, rect(26.0, 96.0, 400.0, 156.0), CYAN);
            let mut lines = vec![(format!("{} bestanden uitgepakt, {}", s.files, human(s.written)), WHITE)];
            if v.consume && s.archive_deleted {
                lines.push((
                    format!("Archief opgeruimd. Piek {} in plaats van {}.", human(s.peak), human(s.naive_peak)),
                    ORANGE,
                ));
            }
            if s.resumed > 0 {
                lines.push((format!("Verder gegaan na een onderbroken run ({} al klaar).", s.resumed), DIM));
            }
            if !s.problems.is_empty() {
                let n = s.problems.len();
                let first: Vec<&str> = s.problems.iter().take(2).map(String::as_str).collect();
                lines.push((format!("{n} overgeslagen: {}", first.join("; ")), ROSE));
            }
            for (i, (l, c)) in lines.iter().enumerate() {
                let y = 158.0 + i as f32 * 22.0;
                p.text(l, &p.f.body, rect(28.0, y, 420.0, y + 20.0), *c);
            }
        }
        Phase::Failed(msg) => {
            p.text("Gestopt", &p.f.big, rect(26.0, 96.0, 400.0, 156.0), ROSE);
            // Long messages (a refusal lists every entry) are cut off above the button.
            let area = rect(28.0, 158.0, 410.0, 246.0);
            unsafe { rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            p.text(msg, &p.f.body_wrap, area, with_alpha(WHITE, 0.9));
            unsafe { rt.PopAxisAlignedClip() };
        }
    }

    for (btn, label, primary, r) in buttons(&v.phase) {
        button(p, label, primary, hover == Some(btn), r);
    }
}

/// A rounded button; the primary one has the cyan to violet gradient.
pub(crate) fn button(p: &Painter, label: &str, primary: bool, hot: bool, r: D2D_RECT_F) {
    use windows::core::Interface;
    if primary {
        p.round(r, 9.0, &p.b.bar.cast().unwrap());
        if hot {
            p.round(r, 9.0, &p.color(with_alpha(WHITE, 0.15)).cast().unwrap());
        }
        p.text(label, &p.f.button, r, rgba(0.05, 0.05, 0.14, 1.0));
    } else {
        p.round(r, 9.0, &p.color(with_alpha(WHITE, if hot { 0.18 } else { 0.09 })).cast().unwrap());
        p.text(label, &p.f.button, r, WHITE);
    }
}

/// Draws one frame of `view` at time `t` into a PNG at twice the normal size.
pub fn snapshot(view: &View, t: f32, path: &Path) -> windows::core::Result<()> {
    render_png(path, |p| draw(p, view, t, &stars(), None))
}

/// Renders one frame with `paint` into a PNG at twice the normal size.
pub(crate) fn render_png(path: &Path, paint: impl Fn(&Painter)) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA,
        IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmap((WIDTH * 2.0) as u32, (HEIGHT * 2.0) as u32, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 192.0,
            dpiY: 192.0,
            ..Default::default()
        };
        let rt = d2d.CreateWicBitmapRenderTarget(&bitmap, &props)?;
        let b = brushes(&rt)?;
        let f = fonts(&dw)?;
        rt.BeginDraw();
        paint(&Painter { rt: &rt, b: &b, f: &f });
        rt.EndDraw(None, None)?;

        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), 0x4000_0000)?; // GENERIC_WRITE
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.unwrap();
        frame.Initialize(None)?;
        frame.WriteSource(&bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}

/// The window and everything it drives.
struct Window {
    hwnd: HWND,
    d2d: ID2D1Factory,
    fonts: Fonts,
    target: Option<(ID2D1HwndRenderTarget, Brushes)>,
    shared: Arc<Mutex<View>>,
    job: Option<Job>,
    worker: Option<JoinHandle<Result<Report, Error>>>,
    /// Bytes written so far, also in the middle of a big file.
    live: Arc<AtomicU64>,
    result: Option<Result<Report, Error>>,
    cancelled: bool,
    clock: Instant,
    started: Option<Instant>,
    stars: Vec<Star>,
    hover: Option<Button>,
    tracking: bool,
}

impl Window {
    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) as f32 / 96.0 }
    }

    fn phase(&self) -> Phase {
        self.shared.lock().unwrap().phase.clone()
    }

    fn start(&mut self) {
        let Some(job) = self.job.take() else { return };
        self.shared.lock().unwrap().phase = Phase::Running;
        self.started = Some(Instant::now());
        let shared = self.shared.clone();
        let live = self.live.clone();
        self.worker = Some(std::thread::spawn(move || {
            extract_live(&job.archive, &job.dest, &job.opts, |p: &Progress| {
                let mut v = shared.lock().unwrap();
                v.done = p.done;
                v.total = p.total;
                v.written = p.written;
                v.total_bytes = p.total_bytes;
                v.allocated = p.archive_allocated;
                v.current = p.name.to_string();
            }, Some(live))
        }));
    }

    /// Picks up the worker's result once it is done.
    fn poll(&mut self) {
        if let Some(started) = self.started {
            if self.result.is_none() {
                let mut v = self.shared.lock().unwrap();
                v.elapsed = started.elapsed().as_secs_f32();
                v.written = v.written.max(self.live.load(Ordering::Relaxed));
            }
        }
        if !self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            return;
        }
        let result = self.worker.take().unwrap().join().unwrap_or_else(|_| {
            Err(Error::Fatal("interne fout tijdens het uitpakken".into()))
        });
        let phase = match &result {
            Ok(r) => Phase::Done(Summary {
                files: r.files,
                written: r.written,
                peak: r.peak,
                naive_peak: r.naive_peak(),
                archive_deleted: r.archive_deleted,
                problems: r.problems.iter().map(|p| p.to_string()).collect(),
                resumed: r.resumed,
            }),
            Err(e) => Phase::Failed(e.to_string()),
        };
        self.shared.lock().unwrap().phase = phase;
        self.result = Some(result);
        // For tests: close by itself a moment after finishing.
        if let Some(ms) = std::env::var(AUTOCLOSE_ENV).ok().and_then(|v| v.parse::<u32>().ok()) {
            unsafe { SetTimer(Some(self.hwnd), 2, ms, None) };
        }
    }

    fn click(&mut self, b: Button) {
        match b {
            Button::Start => self.start(),
            Button::Cancel => {
                self.cancelled = true;
                unsafe { DestroyWindow(self.hwnd).ok() };
            }
            Button::OpenFolder => {
                let dest = self.shared.lock().unwrap().dest.clone();
                let _ = std::process::Command::new("explorer.exe").arg(dest).spawn();
                unsafe { DestroyWindow(self.hwnd).ok() };
            }
            Button::Close => unsafe {
                DestroyWindow(self.hwnd).ok();
            },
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
        let view = self.shared.lock().unwrap().clone();
        let t = self.clock.elapsed().as_secs_f32();
        let (rt, b) = self.target.as_ref().unwrap();
        unsafe { rt.BeginDraw() };
        draw(&Painter { rt, b, f: &self.fonts }, &view, t, &self.stars, self.hover);
        if unsafe { rt.EndDraw(None, None) }.is_err() {
            // Device lost: build the target again on the next frame.
            self.target = None;
        }
        Ok(())
    }
}

pub(crate) fn mouse_pos(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xffff) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
    (x / scale, y / scale)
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
        WM_DPICHANGED => {
            let r = unsafe { &*(lparam.0 as *const RECT) };
            win.target = None;
            unsafe {
                SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE).ok();
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // Everything but the buttons drags the window.
            let mut pt = windows::Win32::Foundation::POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            };
            unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt).ok().ok() };
            let s = win.scale();
            if hit(pt.x as f32 / s, pt.y as f32 / s, &win.phase()).is_some() {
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
            win.hover = hit(x, y, &win.phase());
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
            if let Some(b) = hit(x, y, &win.phase()) {
                win.click(b);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let phase = win.phase();
            let list = buttons(&phase);
            let key = wparam.0 as u16;
            if key == VK_RETURN.0 {
                if let Some((b, ..)) = list.iter().find(|x| x.2) {
                    win.click(*b);
                }
            } else if key == VK_ESCAPE.0 && !matches!(phase, Phase::Running) {
                let b = if matches!(phase, Phase::Confirm) { Button::Cancel } else { Button::Close };
                win.click(b);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Not while extracting: stopping halfway can leave a consumed archive half gone.
            match win.phase() {
                Phase::Running => {}
                Phase::Confirm => win.click(Button::Cancel),
                _ => win.click(Button::Close),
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

/// Creates a SpaceZip style window: borderless, rounded, dark, with a shadow,
/// centred on the primary monitor and sized for the system DPI. Not shown yet.
pub(crate) fn create_window(
    class: PCWSTR,
    title: &str,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> windows::core::Result<HWND> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as *const u16)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        // Centre on the work area of the primary monitor, at the system DPI.
        let mut work = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))?;
        let s = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
        let (w, h) = ((WIDTH * s) as i32, (HEIGHT * s) as i32);
        let x = work.left + (work.right - work.left - w) / 2;
        let y = work.top + (work.bottom - work.top - h) / 2;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
            class,
            &HSTRING::from(title),
            WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const c_void, 4);
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        // A one pixel frame gives the borderless window the normal shadow.
        let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0 });
        Ok(hwnd)
    }
}

/// Runs the message loop until the window is destroyed.
pub(crate) fn message_loop() {
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Shows the window and runs `job`. Returns `None` when the user cancelled
/// before anything happened, otherwise the result of the extraction.
pub fn run(job: Job) -> windows::core::Result<Option<Result<Report, Error>>> {
    unsafe {
        let title = format!(
            "SpaceZip: {}",
            job.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        );
        let hwnd = create_window(w!("SpaceZipPopup"), &title, wndproc)?;

        let view = View::new(&job.archive, &job.dest, job.opts.consume, job.confirm);
        let confirm = job.confirm;
        let win = Box::new(Window {
            hwnd,
            d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
            fonts: fonts(&DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?)?,
            target: None,
            shared: Arc::new(Mutex::new(view)),
            job: Some(job),
            worker: None,
            live: Arc::new(AtomicU64::new(0)),
            result: None,
            cancelled: false,
            clock: Instant::now(),
            started: None,
            stars: stars(),
            hover: None,
            tracking: false,
        });
        let ptr = Box::into_raw(win);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        if !confirm {
            (*ptr).start();
        }
        SetTimer(Some(hwnd), 1, 16, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        message_loop();
        let mut win = Box::from_raw(ptr);
        // The window only closes after the worker finished, but be safe.
        if let Some(w) = win.worker.take() {
            win.result = Some(w.join().unwrap_or_else(|_| Err(Error::Fatal("interne fout".into()))));
        }
        if win.cancelled {
            return Ok(None);
        }
        Ok(win.result.take())
    }
}
