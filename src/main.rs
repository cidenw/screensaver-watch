#![windows_subsystem = "windows"]

//! Screensaver Watch: a tiny always-available overlay showing how long until
//! the screensaver starts and which programs are holding it off.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_BLK: u32 = WM_APP + 2;
const IDM_SHOW: usize = 1001;
const IDM_TOP: usize = 1002;
const IDM_ADMIN: usize = 1003;
const IDM_EXIT: usize = 1004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static MAIN: AtomicIsize = AtomicIsize::new(0);
static TOP: AtomicBool = AtomicBool::new(true);
static DPI: AtomicU32 = AtomicU32::new(96);
static CUR_H: AtomicI32 = AtomicI32::new(0);
static TASKBAR_MSG: AtomicU32 = AtomicU32::new(0);
static FONT_SMALL: AtomicIsize = AtomicIsize::new(0);
static FONT_BIG: AtomicIsize = AtomicIsize::new(0);
static FONT_BOLD: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone)]
struct Item {
    cat: String,
    name: String,
    blocks: bool, // true if this category prevents the screensaver
}

struct Blockers {
    ready: bool,
    need_admin: bool,
    items: Vec<Item>,
}

static BLK: Mutex<Blockers> = Mutex::new(Blockers {
    ready: false,
    need_admin: false,
    items: Vec::new(),
});

// ---------- helpers ----------

fn s(v: i32) -> i32 {
    v * DPI.load(Relaxed) as i32 / 96
}

fn w(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

fn fmt(t: u32) -> String {
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
    } else {
        format!("{:02}:{:02}", t / 60, t % 60)
    }
}

unsafe fn spi(action: u32) -> u32 {
    let mut v: u32 = 0;
    SystemParametersInfoW(action, 0, &mut v as *mut u32 as *mut c_void, 0);
    v
}

fn idle_secs() -> u32 {
    unsafe {
        let mut li = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        GetLastInputInfo(&mut li);
        GetTickCount().wrapping_sub(li.dwTime) / 1000
    }
}

// ---------- screensaver timer ----------

struct Timer {
    label: String,
    big: String,
    tip: String,
    frac: f32,
    kind: u8, // 0 counting, 1 overdue, 2 disabled, 3 running
}

fn timer_state() -> Timer {
    unsafe {
        let active = spi(SPI_GETSCREENSAVEACTIVE) != 0;
        let timeout = spi(SPI_GETSCREENSAVETIMEOUT);
        let running = spi(SPI_GETSCREENSAVERRUNNING) != 0;
        let idle = idle_secs();
        if running {
            Timer {
                label: "Screensaver".into(),
                big: "Running".into(),
                tip: "Screensaver running".into(),
                frac: 1.0,
                kind: 3,
            }
        } else if !active || timeout == 0 {
            Timer {
                label: "Screensaver".into(),
                big: "Disabled".into(),
                tip: "Screensaver disabled".into(),
                frac: 0.0,
                kind: 2,
            }
        } else if idle >= timeout {
            let over = idle - timeout;
            Timer {
                label: "Overdue: something is blocking it".into(),
                big: format!("+{}", fmt(over)),
                tip: format!("Screensaver overdue by {}", fmt(over)),
                frac: 1.0,
                kind: 1,
            }
        } else {
            let rem = timeout - idle;
            Timer {
                label: "Screensaver starts in".into(),
                big: fmt(rem),
                tip: format!("Screensaver in {}", fmt(rem)),
                frac: idle as f32 / timeout as f32,
                kind: 0,
            }
        }
    }
}

// ---------- blockers (powercfg /requests) ----------

fn parse(out: &str) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let mut cat = String::new();
    for line in out.lines() {
        let t = line.trim_end();
        if t.trim().is_empty() {
            continue;
        }
        let body = t.trim_end_matches(':');
        if !line.starts_with(' ')
            && t.ends_with(':')
            && !body.is_empty()
            && body.chars().all(|c| c.is_ascii_uppercase())
        {
            cat = body.to_string();
            continue;
        }
        if t.trim() == "None." {
            continue;
        }
        if let Some(rest) = t.strip_prefix('[') {
            if let Some(i) = rest.find(']') {
                let path = rest[i + 1..].trim();
                let name = path.rsplit('\\').next().unwrap_or(path).to_string();
                items.push(Item {
                    blocks: cat == "DISPLAY",
                    cat: cat.clone(),
                    name,
                });
            }
        } else if let Some(last) = items.last_mut() {
            // reason line, e.g. "Video Wake Lock"
            if !last.name.contains(" - ") {
                last.name = format!("{} - {}", last.name, t.trim());
            }
        }
    }
    items
}

fn scan() -> Blockers {
    let out = Command::new("powercfg")
        .arg("/requests")
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) => {
            let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&o.stderr));
            let need_admin = text.to_lowercase().contains("administrator");
            Blockers {
                ready: true,
                need_admin,
                items: if need_admin { Vec::new() } else { parse(&text) },
            }
        }
        Err(_) => Blockers {
            ready: true,
            need_admin: false,
            items: Vec::new(),
        },
    }
}

fn poller() {
    loop {
        let r = scan();
        *BLK.lock().unwrap() = r;
        let h = MAIN.load(Relaxed);
        if h != 0 {
            unsafe {
                PostMessageW(h, WM_BLK, 0, 0);
            }
        }
        std::thread::sleep(Duration::from_secs(4));
    }
}

/// (category, text, kind) where kind: 0 = blocks screensaver, 1 = sleep-only, 2 = info, 3 = ok
fn blocker_lines() -> Vec<(String, String, u8)> {
    let b = BLK.lock().unwrap();
    let mut v = Vec::new();
    if !b.ready {
        v.push((String::new(), "Scanning...".to_string(), 2));
    } else if b.need_admin {
        v.push((String::new(), "Admin rights needed to list blockers".to_string(), 2));
        v.push((String::new(), "Tray menu > Relaunch as administrator".to_string(), 2));
    } else if b.items.is_empty() {
        v.push((String::new(), "Nothing is blocking".to_string(), 3));
    } else {
        // screensaver blockers first
        let mut sorted = b.items.clone();
        sorted.sort_by_key(|i| !i.blocks);
        let total = sorted.len();
        for (n, i) in sorted.into_iter().enumerate() {
            if n == 7 && total > 8 {
                v.push((String::new(), format!("+{} more", total - 7), 2));
                break;
            }
            v.push((i.cat, i.name, if i.blocks { 0 } else { 1 }));
        }
    }
    v
}

// ---------- settings (portable: ini next to the exe) ----------

fn ini_path() -> std::path::PathBuf {
    let mut p = std::env::current_exe().unwrap_or_default();
    p.set_extension("ini");
    p
}

fn load_ini() -> Option<(i32, i32)> {
    let text = std::fs::read_to_string(ini_path()).ok()?;
    let (mut x, mut y) = (None, None);
    for l in text.lines() {
        if let Some((k, v)) = l.split_once('=') {
            match k.trim() {
                "top" => TOP.store(v.trim() != "0", Relaxed),
                "x" => x = v.trim().parse().ok(),
                "y" => y = v.trim().parse().ok(),
                _ => {}
            }
        }
    }
    Some((x?, y?))
}

unsafe fn save_ini(hwnd: HWND) {
    let mut r: RECT = zeroed();
    if GetWindowRect(hwnd, &mut r) != 0 {
        let _ = std::fs::write(
            ini_path(),
            format!("top={}\nx={}\ny={}\n", TOP.load(Relaxed) as i32, r.left, r.top),
        );
    }
}

// ---------- drawing ----------

unsafe fn fill(dc: HDC, x: i32, y: i32, wd: i32, h: i32, c: u32) {
    let b = CreateSolidBrush(c);
    let r = RECT { left: x, top: y, right: x + wd, bottom: y + h };
    FillRect(dc, &r, b);
    DeleteObject(b);
}

unsafe fn text(dc: HDC, t: &str, x: i32, y: i32, wd: i32, h: i32, c: u32, font: isize, flags: u32) {
    let wide: Vec<u16> = t.encode_utf16().collect();
    SelectObject(dc, font);
    SetTextColor(dc, c);
    SetBkMode(dc, TRANSPARENT as i32);
    let mut r = RECT { left: x, top: y, right: x + wd, bottom: y + h };
    DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut r, flags | DT_NOPREFIX | DT_SINGLELINE);
}

fn btn_rects() -> (RECT, RECT) {
    let cw = s(300);
    let pin = RECT { left: cw - s(66), top: s(6), right: cw - s(30), bottom: s(26) };
    let close = RECT { left: cw - s(26), top: s(6), right: cw - s(6), bottom: s(26) };
    (pin, close)
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: RECT = zeroed();
    GetClientRect(hwnd, &mut rc);
    let (cw, ch) = (rc.right, rc.bottom);
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, cw, ch);
    let old = SelectObject(mem, bmp);

    let (small, big, bold) = (
        FONT_SMALL.load(Relaxed),
        FONT_BIG.load(Relaxed),
        FONT_BOLD.load(Relaxed),
    );
    let dim = rgb(150, 154, 166);
    let green = rgb(110, 200, 140);
    let amber = rgb(255, 170, 60);

    fill(mem, 0, 0, cw, ch, rgb(24, 26, 32));

    let t = timer_state();
    let accent = match t.kind {
        0 => green,
        1 => amber,
        2 => rgb(140, 140, 150),
        _ => rgb(120, 170, 255),
    };

    // header
    text(mem, &t.label, s(14), s(8), cw - s(90), s(18), dim, small, DT_LEFT);
    let (pin, close) = btn_rects();
    let top = TOP.load(Relaxed);
    fill(mem, pin.left, pin.top, pin.right - pin.left, pin.bottom - pin.top,
        if top { rgb(70, 110, 200) } else { rgb(50, 54, 64) });
    text(mem, "Pin", pin.left, pin.top, pin.right - pin.left, pin.bottom - pin.top,
        rgb(235, 235, 240), small, DT_CENTER | DT_VCENTER);
    fill(mem, close.left, close.top, close.right - close.left, close.bottom - close.top, rgb(50, 54, 64));
    text(mem, "x", close.left, close.top, close.right - close.left, close.bottom - close.top,
        rgb(235, 235, 240), small, DT_CENTER | DT_VCENTER);

    // big timer + progress bar
    text(mem, &t.big, s(12), s(24), cw - s(24), s(48), accent, big, DT_LEFT | DT_VCENTER);
    let (bx, bw) = (s(14), cw - s(28));
    fill(mem, bx, s(76), bw, s(6), rgb(48, 52, 62));
    fill(mem, bx, s(76), (bw as f32 * t.frac.clamp(0.0, 1.0)) as i32, s(6), accent);

    // blockers
    text(mem, "POWER REQUESTS", s(14), s(88), cw - s(28), s(16), dim, bold, DT_LEFT);
    let mut y = s(106);
    for (cat, name, kind) in blocker_lines() {
        let col = match kind {
            0 => amber,
            1 => dim,
            3 => green,
            _ => dim,
        };
        if cat.is_empty() {
            text(mem, &name, s(14), y, cw - s(28), s(18), col, small, DT_LEFT | DT_END_ELLIPSIS);
        } else {
            text(mem, &cat, s(14), y, s(76), s(18), col, bold, DT_LEFT);
            text(mem, &name, s(92), y, cw - s(106), s(18),
                if kind == 0 { rgb(240, 240, 245) } else { dim }, small, DT_LEFT | DT_END_ELLIPSIS);
        }
        y += s(18);
    }

    BitBlt(hdc, 0, 0, cw, ch, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

unsafe fn mkfont(height: i32, weight: i32, face: &str) -> isize {
    CreateFontW(
        -height, 0, 0, 0, weight, 0, 0, 0,
        DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32, DEFAULT_PITCH as u32, w(face).as_ptr(),
    )
}

// ---------- window / tray ----------

unsafe fn fit(hwnd: HWND) {
    let n = blocker_lines().len().max(1) as i32;
    let h = s(106) + n * s(18) + s(10);
    if CUR_H.swap(h, Relaxed) != h {
        SetWindowPos(hwnd, 0, 0, 0, s(300), h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        SetWindowRgn(hwnd, CreateRoundRectRgn(0, 0, s(300) + 1, h + 1, s(14), s(14)), 1);
    }
}

unsafe fn apply_top(hwnd: HWND) {
    let after = if TOP.load(Relaxed) { HWND_TOPMOST } else { HWND_NOTOPMOST };
    SetWindowPos(hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
}

unsafe fn tray(hwnd: HWND, op: u32, tip: &str) {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = LoadIconW(0, IDI_APPLICATION);
    for (i, c) in w(tip).iter().take(127).enumerate() {
        nid.szTip[i] = *c;
    }
    Shell_NotifyIconW(op, &nid);
}

unsafe fn toggle_visible(hwnd: HWND) {
    if IsWindowVisible(hwnd) != 0 {
        ShowWindow(hwnd, SW_HIDE);
    } else {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        apply_top(hwnd);
        InvalidateRect(hwnd, null(), 0);
    }
}

unsafe fn toggle_top(hwnd: HWND) {
    TOP.store(!TOP.load(Relaxed), Relaxed);
    apply_top(hwnd);
    InvalidateRect(hwnd, null(), 0);
    save_ini(hwnd);
}

unsafe fn show_menu(hwnd: HWND) {
    let m = CreatePopupMenu();
    let vis = IsWindowVisible(hwnd) != 0;
    AppendMenuW(m, MF_STRING, IDM_SHOW, w(if vis { "Hide overlay" } else { "Show overlay" }).as_ptr());
    let chk = if TOP.load(Relaxed) { MF_CHECKED } else { 0 };
    AppendMenuW(m, MF_STRING | chk, IDM_TOP, w("Always on top").as_ptr());
    if IsUserAnAdmin() == 0 {
        AppendMenuW(m, MF_STRING, IDM_ADMIN, w("Relaunch as administrator").as_ptr());
    }
    AppendMenuW(m, MF_SEPARATOR, 0, null());
    AppendMenuW(m, MF_STRING, IDM_EXIT, w("Exit").as_ptr());
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, null());
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(m);
}

unsafe fn relaunch_admin(hwnd: HWND) {
    if let Ok(exe) = std::env::current_exe() {
        let r = ShellExecuteW(
            0,
            w("runas").as_ptr(),
            w(&exe.to_string_lossy()).as_ptr(),
            w("--relaunch").as_ptr(),
            null(),
            SW_SHOWNORMAL as i32,
        );
        if r as usize > 32 {
            DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            FONT_SMALL.store(mkfont(s(13), 400, "Segoe UI"), Relaxed);
            FONT_BIG.store(mkfont(s(40), 600, "Segoe UI"), Relaxed);
            FONT_BOLD.store(mkfont(s(12), 700, "Segoe UI"), Relaxed);
            tray(hwnd, NIM_ADD, "Screensaver Watch");
            SetTimer(hwnd, 1, 1000, None);
            0
        }
        WM_TIMER => {
            tray(hwnd, NIM_MODIFY, &timer_state().tip);
            if IsWindowVisible(hwnd) != 0 {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_BLK => {
            fit(hwnd);
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let mut r: RECT = zeroed();
            GetWindowRect(hwnd, &mut r);
            let (cx, cy) = (x - r.left, y - r.top);
            let (pin, close) = btn_rects();
            if inside(&pin, cx, cy) || inside(&close, cx, cy) {
                HTCLIENT as LRESULT
            } else {
                HTCAPTION as LRESULT
            }
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let (pin, close) = btn_rects();
            if inside(&pin, x, y) {
                toggle_top(hwnd);
            } else if inside(&close, x, y) {
                ShowWindow(hwnd, SW_HIDE);
            }
            0
        }
        WM_NCRBUTTONUP | WM_RBUTTONUP => {
            show_menu(hwnd);
            0
        }
        WM_TRAY => {
            match (lp as u32) & 0xFFFF {
                WM_LBUTTONUP => toggle_visible(hwnd),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_EXITSIZEMOVE => {
            save_ini(hwnd);
            0
        }
        WM_COMMAND => {
            match wp & 0xFFFF {
                IDM_SHOW => toggle_visible(hwnd),
                IDM_TOP => toggle_top(hwnd),
                IDM_ADMIN => relaunch_admin(hwnd),
                IDM_EXIT => {
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_DESTROY => {
            save_ini(hwnd);
            tray(hwnd, NIM_DELETE, "");
            PostQuitMessage(0);
            0
        }
        m if m != 0 && m == TASKBAR_MSG.load(Relaxed) => {
            tray(hwnd, NIM_ADD, "Screensaver Watch");
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    unsafe {
        let relaunch = std::env::args().any(|a| a == "--relaunch");

        // single instance (a relaunch waits briefly for the old one to exit)
        let name = w("Local\\ScreensaverWatchSingleton");
        let mut tries = 0;
        loop {
            let h = CreateMutexW(null(), 0, name.as_ptr());
            if GetLastError() != ERROR_ALREADY_EXISTS {
                let _ = h; // keep the mutex for the life of the process
                break;
            }
            CloseHandle(h);
            tries += 1;
            if !relaunch || tries > 30 {
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }

        SetProcessDPIAware();
        DPI.store(GetDpiForSystem().max(96), Relaxed);

        let saved = load_ini();
        let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        let (mut x, mut y) = saved.unwrap_or((GetSystemMetrics(SM_CXSCREEN) - s(300) - s(24), s(24)));
        x = x.clamp(vx, vx + vw - s(100));
        y = y.clamp(vy, vy + vh - s(60));

        let hinst = GetModuleHandleW(null());
        let cls = w("ScreensaverWatchWnd");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: 0,
            hCursor: LoadCursorW(0, IDC_ARROW),
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: 0,
        };
        RegisterClassExW(&wc);
        TASKBAR_MSG.store(RegisterWindowMessageW(w("TaskbarCreated").as_ptr()), Relaxed);

        let mut ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW;
        if TOP.load(Relaxed) {
            ex |= WS_EX_TOPMOST;
        }
        let hwnd = CreateWindowExW(
            ex, cls.as_ptr(), w("Screensaver Watch").as_ptr(), WS_POPUP,
            x, y, s(300), s(150), 0, 0, hinst, null(),
        );
        if hwnd == 0 {
            return;
        }
        MAIN.store(hwnd, Relaxed);
        SetLayeredWindowAttributes(hwnd, 0, 235, LWA_ALPHA);
        fit(hwnd);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        std::thread::spawn(poller);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = null_mut::<c_void>();
    }
}
