//! Run manually on an interactive Windows desktop:
//! cargo test --release --test native -- --ignored --nocapture
//! Set TUCK_IN_EXE to exercise a packaged binary instead of Cargo's target.
#![cfg(windows)]

use std::{
    env, fs,
    path::PathBuf,
    process::{Child, Command},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    UI::WindowsAndMessaging::{
        EnumWindows, GetAncestor, GetPropW, GetWindowLongPtrW, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WindowFromPoint, GA_ROOT,
        GWL_EXSTYLE, WM_APP, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    },
};

const STEP: Duration = Duration::from_millis(40);
const EXIT: u32 = WM_APP + 93;

struct Windows {
    pid: u32,
    tray: HWND,
    main: HWND,
}

fn owned(hwnd: HWND, pid: u32) -> bool {
    let mut owner = 0;
    !hwnd.is_null() && unsafe { GetWindowThreadProcessId(hwnd, &mut owner) } != 0 && owner == pid
}

// Probe the actual window under the settings panel without moving the user's
// pointer or sending clicks. Adjacent samples tolerate a small floating window.
fn overlay_hits(main: HWND) -> Option<usize> {
    let mut bounds = RECT::default();
    if unsafe { GetWindowRect(main, &mut bounds) } == 0
        || bounds.right <= bounds.left
        || bounds.bottom <= bounds.top
    {
        return None;
    }
    let x = bounds.left + (bounds.right - bounds.left) / 2;
    let y = bounds.top + (bounds.bottom - bounds.top) / 2;
    let mut hits = 0;
    for offset in [0, -68, 68] {
        let target = unsafe { WindowFromPoint(POINT { x: x + offset, y }) };
        if target.is_null() {
            return None;
        }
        if target == main || unsafe { GetAncestor(target, GA_ROOT) } == main {
            hits += 1;
        }
    }
    Some(hits)
}

unsafe extern "system" fn find_window(hwnd: HWND, ptr: LPARAM) -> i32 {
    // EnumWindows calls this synchronously with our stack-allocated record.
    let found = unsafe { &mut *(ptr as *mut Windows) };
    if owned(hwnd, found.pid) {
        let mut title = [0u16; 64];
        let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
        if let Some(s) = title.get(..len as usize) {
            if s.iter().copied().eq("Tuck In Rust Tray".encode_utf16()) {
                found.tray = hwnd;
            } else if s.iter().copied().eq("Tuck In".encode_utf16()) {
                found.main = hwnd;
            }
        }
    }
    1
}

struct Instance {
    child: Child,
    windows: Windows,
}

impl Instance {
    fn start() -> Self {
        let exe = env::var_os("TUCK_IN_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_tuck-in")));
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("native-{}-{stamp}", std::process::id()));
        assert!(data.is_absolute());
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        // The child creates this final directory exclusively at startup.
        assert!(!data.try_exists().unwrap(), "the test path must be new");
        println!("Testing {} with {}", exe.display(), data.display());
        let child = Command::new(exe)
            .arg("--native-test")
            .arg(&data)
            .spawn()
            .expect("could not start the native test child");
        let windows = Windows {
            pid: child.id(),
            tray: std::ptr::null_mut(),
            main: std::ptr::null_mut(),
        };
        Self { child, windows }
    }

    fn ensure_running(&mut self) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("test child exited unexpectedly ({status})");
        }
    }

    fn discover(&mut self) {
        let start = Instant::now();
        loop {
            self.ensure_running();
            unsafe {
                EnumWindows(
                    Some(find_window),
                    &mut self.windows as *mut Windows as LPARAM,
                )
            };
            let w = &self.windows;
            if owned(w.tray, w.pid) && owned(w.main, w.pid) {
                println!("PID {} tray {:?} main {:?}", w.pid, w.tray, w.main);
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(25),
                "missing tray or main HWND for PID {}",
                w.pid
            );
            thread::sleep(STEP);
        }
    }

    fn send(&mut self, msg: u32) {
        assert!((WM_APP + 90..=EXIT).contains(&msg));
        self.ensure_running();
        let w = &self.windows;
        assert!(
            owned(w.tray, w.pid),
            "tray HWND no longer belongs to the test child"
        );
        assert_ne!(
            unsafe { PostMessageW(w.tray, msg, 0, 0) },
            0,
            "PostMessageW failed: {}",
            std::io::Error::last_os_error()
        );
    }

    fn expect(&mut self, stage: &str, expanded: bool, passthrough: Option<bool>) {
        let marker: Vec<u16> = "TuckInTestExpanded".encode_utf16().chain([0]).collect();
        let start = Instant::now();
        let mut consecutive = 0;
        loop {
            self.ensure_running();
            let w = &self.windows;
            assert!(
                owned(w.main, w.pid) && owned(w.tray, w.pid),
                "window ownership changed during {stage}"
            );
            let visible = unsafe { IsWindowVisible(w.main) } != 0;
            let ex = unsafe { GetWindowLongPtrW(w.main, GWL_EXSTYLE) } as u32;
            let open = !unsafe { GetPropW(w.main, marker.as_ptr()) }.is_null();
            let pass = ex & WS_EX_TRANSPARENT != 0;
            let hits = passthrough.and_then(|_| overlay_hits(w.main));
            let ok = visible
                && ex & WS_EX_TOPMOST != 0
                && open == expanded
                && passthrough.is_none_or(|v| {
                    pass == v && hits.is_some_and(|n| if v { n == 0 } else { n >= 2 })
                });
            consecutive = if ok { consecutive + 1 } else { 0 };
            if consecutive >= 4 {
                println!(
                    "{stage}: visible={visible} expanded={open} passthrough={pass} hits={hits:?} exstyle={ex:#x}"
                );
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(8),
                "{stage} timed out: visible={visible} expanded={open} passthrough={pass} hits={hits:?} exstyle={ex:#x}");
            thread::sleep(STEP);
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // Only the child handle we spawned is eligible for emergency cleanup.
        // Keep its isolated data in target/ for investigation.
        if matches!(self.child.try_wait(), Ok(None)) {
            if owned(self.windows.tray, self.windows.pid) {
                unsafe { PostMessageW(self.windows.tray, EXIT, 0, 0) };
                for _ in 0..25 {
                    thread::sleep(STEP);
                    if matches!(self.child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                }
            }
            if self.child.kill().is_ok() {
                let _ = self.child.wait();
            }
        }
    }
}

#[test]
#[ignore = "launches an isolated Windows tray and overlay on an interactive desktop"]
fn native_overlay_and_tray() {
    let mut app = Instance::start();
    app.discover();
    app.expect("initial", false, Some(true));
    app.send(WM_APP + 90);
    // The cursor may be inside or outside the drawer. Observe animation state
    // independently of hit testing, without changing the system pointer.
    app.expect("expanded", true, None);
    app.send(WM_APP + 91);
    app.expect("settings", true, Some(false));
    app.send(WM_APP + 92);
    app.expect("collapsed", false, Some(true));
    app.send(EXIT);
    let start = Instant::now();
    loop {
        if let Some(status) = app.child.try_wait().unwrap() {
            assert!(
                status.success(),
                "native test child failed to exit cleanly: {status}"
            );
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "native test child did not exit"
        );
        thread::sleep(STEP);
    }
}
