use crate::i18n::Lang;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    process,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::{IO::CancelSynchronousIo, Pipes::*, Threading::*},
        UI::{
            HiDpi::*,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PWSTR, w},
};

pub fn initial_file_from_args(args: &[OsString]) -> Option<PathBuf> {
    let p = Path::new(args.get(1)?);
    p.extension()?
        .eq_ignore_ascii_case("md")
        .then(|| std::path::absolute(p).unwrap_or_else(|_| p.into()))
}

pub fn bring_to_front(hwnd: HWND) {
    unsafe {
        let zoomed = IsZoomed(hwnd).as_bool();
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        if zoomed && !IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_MAXIMIZE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub struct SingleInstance {
    _lock: Option<File>,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for SingleInstance {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(500));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Takes the lock alone, without a port to be told of files; `None` if another instance has it.
pub fn lock_data(lock: &Path) -> io::Result<Option<File>> {
    match OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(lock) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_line(stream: &mut TcpStream, max: u64) -> io::Result<String> {
    let mut s = String::new();
    if BufReader::new(stream.take(max)).read_line(&mut s)? == 0 || s.len() as u64 >= max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(s.trim_end_matches(['\r', '\n']).into())
}

fn forward(addr: SocketAddr, path: Option<&Path>) -> io::Result<()> {
    let timeout = Duration::from_millis(500);
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    if let Some(pid) = read_line(&mut stream, 32)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|p| *p != 0 && *p != u32::MAX)
    {
        unsafe {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
    stream.set_write_timeout(Some(timeout))?;
    writeln!(stream, "{}", path.unwrap_or(Path::new("")).display())
}

/// None means forwarded. Dispatch every callback to the UI thread for bring_to_front,
/// including None (a launch without a file).
pub fn acquire_single_instance(
    lock: &Path,
    port: u16,
    initial: Option<&Path>,
    on_file: impl Fn(Option<PathBuf>) + Send + Sync + 'static,
) -> io::Result<Option<SingleInstance>> {
    if port == 57391 || (port == 0 && !cfg!(test)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .attributes(FILE_ATTRIBUTE_HIDDEN.0)
        .open(lock)
    {
        Ok(f) => Some(f),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => {
            return forward(addr, initial).map(|_| None);
        }
        Err(_) => None,
    };
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(_) => return forward(addr, initial).map(|_| None),
    };
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let on_file = Arc::new(on_file);
    let worker = thread::Builder::new().spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { break };
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let callback = on_file.clone();
            let stopped = stopped.clone();
            let _ = thread::Builder::new().spawn(move || -> io::Result<()> {
                let timeout = Some(Duration::from_secs(2));
                stream.set_write_timeout(timeout)?;
                stream.set_read_timeout(timeout)?;
                writeln!(stream, "{}", process::id())?;
                let line = read_line(&mut stream, 65536)?;
                if !stopped.load(Ordering::Acquire) {
                    callback((!line.is_empty()).then(|| line.into()));
                }
                Ok(())
            });
        }
    })?;
    Ok(Some(SingleInstance {
        _lock: lock,
        addr,
        stop,
        worker: Some(worker),
    }))
}

fn pipe_name() -> String {
    format!(r"\\.\pipe\MDNote.TouchDict.{}", process::id())
}
fn touch_pipe() -> io::Result<File> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut user = [0usize; 32];
        let mut len = 0;
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(user.as_mut_ptr().cast()),
            size_of_val(&user) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        result?;
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid)?;
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})", sid.display()));
        LocalFree(Some(HLOCAL(sid.0.cast())));
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, 1, &mut sd, None)?;
        sa.lpSecurityDescriptor = sd.0;
        let pipe = CreateNamedPipeW(
            &HSTRING::from(pipe_name()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            8192,
            8,
            0,
            Some(&sa),
        );
        let error = io::Error::last_os_error();
        LocalFree(Some(HLOCAL(sd.0)));
        if pipe.is_invalid() {
            return Err(error);
        }
        Ok(File::from_raw_handle(pipe.0))
    }
}

pub struct TouchDict {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for TouchDict {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let handle = HANDLE(worker.as_raw_handle());
            // Cancellation can race entry into Connect, Read, Write or Flush.
            unsafe {
                loop {
                    let _ = CancelSynchronousIo(handle);
                    if WaitForSingleObject(handle, 20) != WAIT_TIMEOUT {
                        break;
                    }
                }
            }
            let _ = worker.join();
        }
    }
}

fn owns_foreground() -> bool {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
    }
    pid == process::id()
}

/// Enqueue a UI selection request without blocking. Send the serialized JSON on reply.
pub fn serve_touch_dict(
    request: impl Fn(mpsc::Sender<String>) + Send + 'static,
) -> io::Result<TouchDict> {
    start_pipe(request, owns_foreground)
}
fn start_pipe(
    request: impl Fn(mpsc::Sender<String>) + Send + 'static,
    foreground: fn() -> bool,
) -> io::Result<TouchDict> {
    let mut file = touch_pipe()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let worker = thread::Builder::new().spawn(move || {
        let pipe = HANDLE(file.as_raw_handle());
        while !stopped.load(Ordering::Acquire) {
            if let Err(e) = unsafe { ConnectNamedPipe(pipe, None) } {
                if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
                    break;
                }
            }
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let mut point = [0; 8];
            let mut reply = None;
            if matches!(file.read(&mut point), Ok(8)) && foreground() {
                let (tx, rx) = mpsc::channel();
                request(tx);
                reply = rx
                    .recv_timeout(Duration::from_millis(350))
                    .ok()
                    .filter(|s| s.len() <= 8188);
            }
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let text = reply.as_deref().unwrap_or("{}");
            let mut packet = (text.len() as u32).to_le_bytes().to_vec();
            packet.extend(text.as_bytes());
            if file.write_all(&packet).is_ok() {
                unsafe {
                    let _ = FlushFileBuffers(pipe);
                }
            }
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
            }
        }
    })?;
    Ok(TouchDict {
        stop,
        worker: Some(worker),
    })
}

#[derive(Clone, Copy)]
struct Ordinary {
    placement: WINDOWPLACEMENT,
    maximized: bool,
    left: f64,
    right: f64,
}
#[derive(Default)]
struct Mode {
    ordinary: Cell<Option<Ordinary>>,
    region: Cell<(i32, i32, u32)>,
    shadow: Cell<HWND>,
    bitmap: Cell<(i32, i32, u32)>,
}
thread_local! {
 /// Windows threw away what the window showed.
 static EXPOSED:Cell<bool>=const { Cell::new(false) };
 static MODES:RefCell<HashMap<usize,Rc<Mode>>>=RefCell::new(HashMap::new());
}
// Never borrow the map across a Win32 call; SetWindowPos can reenter the subclass.
fn mode(hwnd: HWND) -> Option<Rc<Mode>> {
    MODES.with_borrow(|m| m.get(&(hwnd.0 as usize)).cloned())
}
fn dpi(hwnd: HWND) -> u32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 96,
        n => n,
    }
}

/// Whether the window has to be drawn as a whole: restored, shown again or back from off the screen.
pub fn take_exposed() -> bool {
    EXPOSED.take()
}

/// Takes over the least size of the window and what it needs to be in front.
pub fn install_foreground(hwnd: HWND) -> io::Result<()> {
    if mode(hwnd).is_some() {
        return Ok(());
    }
    unsafe {
        if GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        SetWindowSubclass(hwnd, Some(window_proc), 1, 0).ok()?;
    }
    MODES.with_borrow_mut(|m| m.insert(hwnd.0 as usize, Rc::default()));
    Ok(())
}

pub fn restore_maximized(hwnd: HWND) -> bool {
    (unsafe { IsZoomed(hwnd).as_bool() })
        || mode(hwnd)
            .and_then(|s| s.ordinary.get())
            .is_some_and(|o| o.maximized)
}

pub fn remove_foreground(hwnd: HWND) -> io::Result<()> {
    if mode(hwnd).is_some() {
        update_foreground(hwnd, 0., 0., false, false, Lang::En)?;
        unsafe {
            RemoveWindowSubclass(hwnd, Some(window_proc), 1).ok()?;
        }
        forget_mode(hwnd);
    }
    Ok(())
}
fn forget_mode(hwnd: HWND) {
    if let Some(s) = MODES.with_borrow_mut(|m| m.remove(&(hwnd.0 as usize))) {
        let shadow = s.shadow.take();
        if !shadow.is_invalid() {
            unsafe {
                let _ = DestroyWindow(shadow);
            }
        }
    }
}

pub fn update_foreground(
    hwnd: HWND,
    left: f64,
    right: f64,
    enabled: bool,
    topmost: bool,
    lang: Lang,
) -> io::Result<()> {
    if !left.is_finite() || !right.is_finite() || left < 0. || right < 0. {
        return Err(io::Error::other(
            lang.pick("前台模式边距无效", "invalid foreground insets"),
        ));
    }
    let state = mode(hwnd).ok_or(io::ErrorKind::InvalidInput)?;
    let saved = state.ordinary.get();
    let after = Some(if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    });
    let flags = SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOOWNERZORDER;
    unsafe {
        if enabled == saved.is_some() {
            if enabled {
                if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0) != topmost {
                    SetWindowPos(
                        hwnd,
                        after,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    )?;
                }
                state.edges(hwnd);
            }
            return Ok(());
        }
        let d = dpi(hwnd);
        let px = |v: f64| (v * d as f64 / 96.).round() as i32;
        let mut outer = RECT::default();
        let mut client = RECT::default();
        let mut origin = POINT::default();
        GetWindowRect(hwnd, &mut outer)?;
        GetClientRect(hwnd, &mut client)?;
        ClientToScreen(hwnd, &mut origin).ok()?;
        if let Some(old) = saved {
            let maximize = old.maximized || IsZoomed(hwnd).as_bool();
            let mut frame = client;
            if !maximize {
                frame.right += px(old.left) + px(old.right);
                AdjustWindowRectExForDpi(
                    &mut frame,
                    WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32),
                    false,
                    WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32),
                    d,
                )?;
            }
            state.ordinary.set(None);
            state.hide_shadow();
            state.region.take();
            SetWindowRgn(hwnd, None, true);
            let result = if maximize {
                let mut placement = old.placement;
                placement.showCmd = SW_SHOWMAXIMIZED.0 as u32;
                placement.flags.0 &= !4;
                SetWindowPos(hwnd, after, 0, 0, 0, 0, flags | SWP_NOMOVE | SWP_NOSIZE)
                    .and_then(|_| SetWindowPlacement(hwnd, &placement))
            } else {
                SetWindowPos(
                    hwnd,
                    after,
                    origin.x - px(old.left) + frame.left,
                    origin.y + frame.top,
                    frame.right - frame.left,
                    frame.bottom - frame.top,
                    flags,
                )
            };
            if let Err(e) = result {
                state.ordinary.set(saved);
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    outer.left,
                    outer.top,
                    outer.right - outer.left,
                    outer.bottom - outer.top,
                    flags,
                );
                state.edges(hwnd);
                return Err(e.into());
            }
        } else {
            let width = client
                .right
                .saturating_sub(px(left))
                .saturating_sub(px(right));
            if width <= 0 {
                return Err(io::Error::other(
                    lang.pick("前台模式宽度无效", "invalid foreground width"),
                ));
            }
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            GetWindowPlacement(hwnd, &mut placement)?;
            let maximized = IsZoomed(hwnd).as_bool();
            state.ordinary.set(Some(Ordinary {
                placement,
                maximized,
                left,
                right,
            }));
            if maximized {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            if let Err(e) = SetWindowPos(
                hwnd,
                after,
                origin.x + px(left),
                origin.y,
                width,
                client.bottom,
                flags,
            ) {
                state.ordinary.set(None);
                state.hide_shadow();
                state.region.take();
                SetWindowRgn(hwnd, None, true);
                let _ = SetWindowPlacement(hwnd, &placement);
                return Err(e.into());
            }
            state.edges(hwnd);
        }
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW | RDW_FRAME,
        );
    }
    Ok(())
}

fn hit_test(r: RECT, x: i32, y: i32, dpi: u32) -> u32 {
    let edge = (8 * dpi + 48) as i32 / 96;
    let corner = (12 * dpi + 48) as i32 / 96;
    let (l, t, b, right) = (x - r.left, y - r.top, r.bottom - y - 1, r.right - x - 1);
    if l < corner && t < corner {
        HTTOPLEFT
    } else if right < corner && t < corner {
        HTTOPRIGHT
    } else if l < corner && b < corner {
        HTBOTTOMLEFT
    } else if right < corner && b < corner {
        HTBOTTOMRIGHT
    } else if l < edge {
        HTLEFT
    } else if right < edge {
        HTRIGHT
    } else if t < edge {
        HTTOP
    } else if b < edge {
        HTBOTTOM
    } else {
        HTCLIENT
    }
}

/// How many lines a notch of the wheel is (`u32::MAX` for a page), as set in Windows.
pub fn wheel_lines() -> u32 {
    let mut lines = 3u32;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&mut lines as *mut u32).cast()),
            Default::default(),
        );
    }
    lines
}

/// Whether Windows shows animations inside of windows; Chromium scrolls at once without them.
pub fn animations() -> bool {
    let mut on = windows::core::BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut on as *mut windows::core::BOOL).cast()),
            Default::default(),
        );
    }
    on.as_bool()
}

/// The size of an ordinary window around `client`.
fn framed(hwnd: HWND, mut client: RECT) -> (i32, i32) {
    unsafe {
        let _ = AdjustWindowRectExForDpi(
            &mut client,
            WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32),
            false,
            WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32),
            dpi(hwnd),
        );
    }
    (client.right - client.left, client.bottom - client.top)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        // A redraw the program asks for leaves the update region empty (RDW_INTERNALPAINT).
        if msg == WM_PAINT && GetUpdateRect(hwnd, None, false).as_bool() {
            EXPOSED.set(true);
        }
        if mode(hwnd).is_some_and(|s| s.ordinary.get().is_some()) {
            let zoomed = IsZoomed(hwnd).as_bool();
            match msg {
                WM_NCCALCSIZE => {
                    if zoomed && wp.0 != 0 && lp.0 != 0 {
                        let bounds = lp.0 as *mut RECT;
                        let monitor = MonitorFromRect(bounds, MONITOR_DEFAULTTONEAREST);
                        let mut info = MONITORINFO {
                            cbSize: size_of::<MONITORINFO>() as u32,
                            ..Default::default()
                        };
                        if GetMonitorInfoW(monitor, &mut info).as_bool() {
                            *bounds = info.rcWork;
                        }
                    }
                    return LRESULT(0);
                }
                // The window's region turns the frame of DWM off, and Windows would draw the
                // classic title bar and its buttons over the page: with every change of the
                // focus, the title or the icon. 0xAE and 0xAF: WM_NCUAHDRAWCAPTION, -FRAME.
                WM_NCPAINT | 0xAE | 0xAF => return LRESULT(0),
                WM_NCACTIVATE => return DefSubclassProc(hwnd, msg, wp, LPARAM(-1)),
                WM_SETTEXT | WM_SETICON => {
                    let style = GetWindowLongW(hwnd, GWL_STYLE);
                    let shown = style as u32 & WS_VISIBLE.0 != 0;
                    // Nothing is drawn for a window that is not visible.
                    if shown {
                        SetWindowLongW(hwnd, GWL_STYLE, (style as u32 & !WS_VISIBLE.0) as i32);
                    }
                    let result = DefSubclassProc(hwnd, msg, wp, lp);
                    if shown {
                        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32 | WS_VISIBLE.0;
                        SetWindowLongW(hwnd, GWL_STYLE, style as i32);
                    }
                    return result;
                }
                WM_NCHITTEST => {
                    let mut rect = RECT::default();
                    let hit = if !zoomed && GetWindowRect(hwnd, &mut rect).is_ok() {
                        hit_test(
                            rect,
                            lp.0 as i16 as i32,
                            (lp.0 >> 16) as i16 as i32,
                            dpi(hwnd),
                        )
                    } else {
                        HTCLIENT
                    };
                    return LRESULT(hit as isize);
                }
                // winit asks for the size there is whenever the layout changes, and adds a frame
                // to it, which there is none of now.
                WM_WINDOWPOSCHANGING if lp.0 != 0 => {
                    let pos = &mut *(lp.0 as *mut WINDOWPOS);
                    let mut client = RECT::default();
                    if pos.flags.contains(SWP_NOMOVE)
                        && !pos.flags.contains(SWP_NOSIZE)
                        && GetClientRect(hwnd, &mut client).is_ok()
                    {
                        let framed = framed(hwnd, client);
                        if (pos.cx, pos.cy) == framed {
                            pos.flags |= SWP_NOSIZE;
                        }
                    }
                }
                WM_GETMINMAXINFO if lp.0 != 0 => {
                    let result = DefSubclassProc(hwnd, msg, wp, lp);
                    let d = dpi(hwnd) as i32;
                    (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                        x: 320 * d / 96,
                        y: 360 * d / 96,
                    };
                    return result;
                }
                _ => {}
            }
        }
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if let Some(state) = mode(hwnd) {
            match msg {
                // Not left to winit, which resizes the window with every change of its limits.
                WM_GETMINMAXINFO if lp.0 != 0 && state.ordinary.get().is_none() => {
                    let d = dpi(hwnd) as i32;
                    let least = RECT {
                        right: 900 * d / 96,
                        bottom: 600 * d / 96,
                        ..Default::default()
                    };
                    let (x, y) = framed(hwnd, least);
                    (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x, y };
                }
                WM_SIZE | WM_WINDOWPOSCHANGED | WM_DPICHANGED if state.ordinary.get().is_some() => {
                    state.edges(hwnd)
                }
                WM_SHOWWINDOW if wp.0 == 0 => state.hide_shadow(),
                WM_DESTROY | WM_NCDESTROY => forget_mode(hwnd),
                _ => {}
            }
        }
        result
    }
}

impl Mode {
    fn hide_shadow(&self) {
        if !self.shadow.get().is_invalid() {
            unsafe {
                let _ = ShowWindow(self.shadow.get(), SW_HIDE);
            }
        }
    }
    fn edges(&self, hwnd: HWND) {
        unsafe {
            if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
                self.hide_shadow();
                return;
            }
            if IsZoomed(hwnd).as_bool() {
                self.hide_shadow();
                if self.region.take().0 != 0 {
                    SetWindowRgn(hwnd, None, true);
                }
                return;
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return;
            }
            let (width, height, d) = (r.right - r.left, r.bottom - r.top, dpi(hwnd));
            if width <= 0 || height <= 0 {
                return;
            }
            if self.region.replace((width, height, d)) != (width, height, d) {
                let region = CreateRectRgn(0, 0, width + 1, height + 1);
                if region.is_invalid() || SetWindowRgn(hwnd, Some(region), true) == 0 {
                    self.region.take();
                    if !region.is_invalid() {
                        let _ = DeleteObject(region.into());
                    }
                }
            }
            if self.shadow.get().is_invalid() {
                let instance = HINSTANCE(GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) as _);
                let class = WNDCLASSW {
                    lpfnWndProc: Some(shadow_proc),
                    hInstance: instance,
                    lpszClassName: w!("MDNoteForegroundShadow"),
                    ..Default::default()
                };
                if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                    return;
                }
                let Ok(shadow) = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class.lpszClassName,
                    None,
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance),
                    None,
                ) else {
                    return;
                };
                self.shadow.set(shadow);
            }
            let pad = (20 * d).div_ceil(96) as i32;
            let pos = POINT {
                x: r.left - pad,
                y: r.top - pad,
            };
            let size = SIZE {
                cx: width + 2 * pad,
                cy: height + 2 * pad,
            };
            let key = (size.cx, size.cy, d);
            if self.bitmap.get() != key {
                if !draw_shadow(self.shadow.get(), pos, size, pad, d) {
                    return;
                }
                self.bitmap.set(key);
            }
            let _ = SetWindowPos(
                self.shadow.get(),
                Some(hwnd),
                pos.x,
                pos.y,
                size.cx,
                size.cy,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

unsafe extern "system" fn shadow_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(-1);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn draw_shadow(hwnd: HWND, pos: POINT, size: SIZE, pad: i32, dpi: u32) -> bool {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return false;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let mut ok = false;
        if let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bitmap.into());
            let pixels = std::slice::from_raw_parts_mut(
                bits.cast::<u32>(),
                size.cx as usize * size.cy as usize,
            );
            pixels.fill(0);
            let sigma = 6. * dpi as f64 / 96.;
            let distance = |i: i32, n: i32| ((pad - i.min(n - 1 - i)) as f64 - 0.5).max(0.).powi(2);
            for y in 0..size.cy {
                let dy = distance(y, size.cy);
                let end = if dy == 0. { pad } else { size.cx - pad };
                for x in (0..end).chain(size.cx - pad..size.cx) {
                    let alpha = 100. * ((distance(x, size.cx) + dy) / (-2. * sigma * sigma)).exp();
                    pixels[y as usize * size.cx as usize + x as usize] =
                        (alpha.round() as u32) << 24;
                }
            }
            let blend = BLENDFUNCTION {
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
                ..Default::default()
            };
            ok = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pos),
                Some(&size),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok();
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
        }
        let _ = DeleteDC(dc);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn touch_dict_round_trip() {
        let server = start_pipe(
            |reply| reply.send(r#"{"text":"选中"}"#.into()).unwrap(),
            || true,
        )
        .unwrap();
        let mut client = OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name())
            .unwrap();
        client.write_all(&[0; 8]).unwrap();
        let mut size = [0; 4];
        client.read_exact(&mut size).unwrap();
        let mut bytes = vec![0; u32::from_le_bytes(size) as usize];
        client.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, r#"{"text":"选中"}"#.as_bytes());
        drop(client);
        drop(server);
        let (tx, held) = mpsc::channel();
        let timeout = start_pipe(move |reply| tx.send(reply).unwrap(), || true).unwrap();
        let mut client = OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name())
            .unwrap();
        let start = std::time::Instant::now();
        client.write_all(&[0; 8]).unwrap();
        let mut packet = [0; 6];
        client.read_exact(&mut packet).unwrap();
        assert_eq!(&packet, b"\x02\0\0\0{}");
        assert!(start.elapsed() >= Duration::from_millis(340));
        assert!(held.try_recv().unwrap().send("late".into()).is_err());
        drop(client);
        drop(timeout);
        let idle = serve_touch_dict(|_| panic!()).unwrap();
        let _client = OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name())
            .unwrap();
        drop(idle);
    }
    #[test]
    fn single_instance_forward() {
        let lock = std::env::temp_dir().join(format!("MDNote-test-{}.lock", process::id()));
        let (tx, rx) = mpsc::channel();
        let primary = acquire_single_instance(&lock, 0, None, move |p| tx.send(p).unwrap())
            .unwrap()
            .unwrap();
        let port = primary.addr.port();
        assert!(File::open(&lock).is_err());
        assert!(acquire_single_instance(&lock, 57391, None, |_| panic!()).is_err());
        let file = initial_file_from_args(&[
            "test".into(),
            lock.with_extension("中文.MD").into_os_string(),
        ])
        .unwrap();
        for path in [Some(file), None] {
            assert!(
                acquire_single_instance(&lock, port, path.as_deref(), |_| panic!())
                    .unwrap()
                    .is_none()
            );
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), path);
        }
        drop(primary);
        std::fs::remove_file(lock).unwrap();
    }
    #[test]
    fn resize_edges_at_high_dpi() {
        let r = RECT {
            left: -500,
            top: 0,
            right: 0,
            bottom: 500,
        };
        for (x, y, hit) in [
            (-484, 16, HTTOPLEFT),
            (-17, 16, HTTOPRIGHT),
            (-484, 483, HTBOTTOMLEFT),
            (-17, 483, HTBOTTOMRIGHT),
            (-250, 11, HTTOP),
            (-250, 488, HTBOTTOM),
            (-489, 200, HTLEFT),
            (-12, 200, HTRIGHT),
            (-250, 12, HTCLIENT),
        ] {
            assert_eq!(hit_test(r, x, y, 144), hit);
        }
    }
    #[test]
    fn hidden_window_mode_restore() {
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                WS_OVERLAPPEDWINDOW,
                30,
                30,
                1100,
                700,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut before = RECT::default();
            GetWindowRect(hwnd, &mut before).unwrap();
            install_foreground(hwnd).unwrap();
            assert!(update_foreground(hwnd, f64::NAN, 0., true, true, Lang::En).is_err());
            update_foreground(hwnd, 120., 80., true, true, Lang::En).unwrap();
            assert_ne!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
                0
            );
            remove_foreground(hwnd).unwrap();
            let mut after = RECT::default();
            GetWindowRect(hwnd, &mut after).unwrap();
            DestroyWindow(hwnd).unwrap();
            assert_eq!(before, after);
        }
    }
}
