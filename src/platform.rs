use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
static NATIVE_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn test_mode() {
    NATIVE_TEST.store(true, Ordering::Release);
}
/// Query the current Windows animation preference without changing it.
/// Keep the normal transition if the system cannot report a preference.
pub fn reduced_motion() -> bool {
    // SPI_GETCLIENTAREAANIMATION writes a Win32 BOOL (four bytes).
    let mut enabled = 1_i32;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            std::ptr::from_mut(&mut enabled).cast(),
            0,
        )
    };
    ok != 0 && enabled == 0
}
pub fn mark_open(h: isize, open: bool) {
    unsafe {
        let key = wide("TuckInTestExpanded");
        if open {
            SetPropW(h as _, key.as_ptr(), 1usize as _);
        } else {
            RemovePropW(h as _, key.as_ptr());
        }
    }
}
// Always poll tray commands. Only pointer-driven paints may be suppressed.
static WAKE: std::sync::RwLock<crate::scene::Rect> =
    std::sync::RwLock::new(crate::scene::Rect::EVERYTHING);
pub fn wake_area(area: crate::scene::Rect) {
    *WAKE.write().unwrap() = area;
}
/// Wake the renderer when a pointer crosses into the overlay. A stationary
/// pointer and a closed drawer do not need continuous full-screen redraws.
pub fn watch_cursor(ctx: crate::scene::Context) {
    std::thread::spawn(move || {
        let mut last = cursor();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(18));
            let pt = cursor();
            let moved = pt.x != last.x || pt.y != last.y;
            last = pt;
            if COMMAND.load(Ordering::Acquire) != 0
                || moved
                    && WAKE
                        .read()
                        .unwrap()
                        .contains(crate::scene::pos2(pt.x as f32, pt.y as f32))
            {
                ctx.request_repaint();
            }
        }
    });
}
const TRAY: u32 = WM_APP + 111;
static COMMAND: AtomicU32 = AtomicU32::new(0);
pub fn command() -> u32 {
    COMMAND.swap(0, Ordering::AcqRel)
}
pub fn try_cursor() -> Option<POINT> {
    let mut p = POINT::default();
    (unsafe { GetCursorPos(&mut p) } != 0).then_some(p)
}
pub fn cursor() -> POINT {
    try_cursor().unwrap_or_default()
}
pub fn monitor(active: bool) -> RECT {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        let p = if active {
            cursor()
        } else {
            POINT { x: 0, y: 0 }
        };
        GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut info);
        info.rcWork
    }
}
pub fn allowed(scope: usize) -> bool {
    unsafe {
        let h = GetForegroundWindow();
        if h.is_null() {
            return true;
        }
        let mut name = [0; 96];
        let len = GetClassNameW(h, name.as_mut_ptr(), 96);
        let class = String::from_utf16_lossy(&name[..len as usize]);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return true;
        }
        if scope == 2 || (scope == 1 && IsZoomed(h) != 0) {
            return false;
        }
        let mut r = RECT::default();
        let mut m = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        GetWindowRect(h, &mut r);
        GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m);
        let b = m.rcMonitor;
        !(r.left <= b.left && r.top <= b.top && r.bottom >= b.bottom && r.right >= b.right)
    }
}
pub fn place(h: isize, r: RECT) {
    unsafe {
        // Suppress Win32's implicit non-client padding on a captionless GPUI
        // popup. Desktop coordinates and client coordinates now share an origin.
        let style = GetWindowLongPtrW(h as _, GWL_STYLE) as u32;
        let overlay = (style | WS_POPUP) & !(WS_CAPTION | WS_THICKFRAME | WS_SYSMENU);
        if overlay != style {
            SetWindowLongPtrW(h as _, GWL_STYLE, overlay as isize);
        }
        SetWindowPos(
            h as _,
            HWND_TOPMOST,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}
pub fn passthrough(h: isize) -> bool {
    unsafe { GetWindowLongPtrW(h as _, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT != 0 }
}
pub fn toggle_input(h: isize, pass: bool) {
    unsafe {
        let h = h as HWND;
        let mut bits = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        bits |= WS_EX_TOOLWINDOW;
        bits &= !WS_EX_APPWINDOW;
        if pass {
            bits |= WS_EX_LAYERED | WS_EX_TRANSPARENT
        } else {
            bits &= !(WS_EX_TRANSPARENT | WS_EX_LAYERED)
        }
        SetWindowLongPtrW(h, GWL_EXSTYLE, bits as isize);
    }
}
pub fn focus(h: isize) {
    unsafe {
        SetForegroundWindow(h as HWND);
    }
}
pub fn unique() -> bool {
    unsafe {
        let name = wide("Local\\TuckInPureRust1");
        let lock = CreateMutexW(null(), 0, name.as_ptr());
        if lock.is_null() {
            MessageBoxW(
                null_mut(),
                wide("无法确认是否已有程序在运行。请退出其他 Tuck In 实例后重试。").as_ptr(),
                wide("Tuck In").as_ptr(),
                MB_OK | MB_ICONWARNING,
            );
            return false;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let h = FindWindowW(null(), wide("Tuck In Rust Tray").as_ptr());
            if !h.is_null() {
                PostMessageW(h, WM_APP + 90, 0, 0);
            }
            return false;
        }
        true
    }
}
unsafe extern "system" fn handler(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let action = match msg {
        WM_HOTKEY => 1,
        x if x == WM_APP + 90 => 2,
        x if (WM_APP + 91..=WM_APP + 93).contains(&x) && NATIVE_TEST.load(Ordering::Acquire) => {
            [10, 3, 11][(x - WM_APP - 91) as usize]
        }
        TRAY => match lp as u32 {
            WM_LBUTTONUP => 1,
            WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                AppendMenuW(
                    menu,
                    MF_STRING | MF_GRAYED,
                    0,
                    wide(crate::PRODUCT).as_ptr(),
                );
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                for (id, title) in [
                    (2, "展开 Tuck In"),
                    (3, "收起 Tuck In"),
                    (4, "常驻"),
                    (0, ""),
                    (5, "从左往右弹出（屏幕左侧）"),
                    (6, "从右往左弹出（屏幕右侧）"),
                    (7, "从上往下弹出（屏幕顶部）"),
                    (0, ""),
                    (8, "打开保存目录"),
                    (9, "一键整理桌面文件…"),
                    (10, "偏好设置…"),
                    (0, ""),
                    (11, "退出 Tuck In"),
                ] {
                    AppendMenuW(
                        menu,
                        if id == 0 { MF_SEPARATOR } else { MF_STRING },
                        id,
                        wide(crate::tr(title)).as_ptr(),
                    );
                }
                let p = cursor();
                SetForegroundWindow(hwnd);
                let id = TrackPopupMenu(
                    menu,
                    TPM_RIGHTBUTTON | TPM_RETURNCMD,
                    p.x,
                    p.y,
                    0,
                    hwnd,
                    null(),
                );
                DestroyMenu(menu);
                PostMessageW(hwnd, WM_NULL, 0, 0);
                id as u32
            }
            _ => 0,
        },
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    };
    if action > 0 {
        COMMAND.store(action, Ordering::Release);
    }
    0
}
pub struct Tray {
    data: NOTIFYICONDATAW,
    pub key: bool,
    pub ok: bool,
}
impl Tray {
    pub fn new() -> Self {
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = wide("TuckInRustEvents");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(handler),
                lpszClassName: class.as_ptr(),
                hInstance: instance,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                wide("Tuck In Rust Tray").as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as _,
                hWnd: h,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: TRAY,
                hIcon: LoadIconW(instance, 1usize as _),
                ..Default::default()
            };
            if data.hIcon.is_null() {
                data.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
            }
            let tip = wide(crate::PRODUCT);
            data.szTip[..tip.len()].copy_from_slice(&tip);
            let ok = Shell_NotifyIconW(NIM_ADD, &data) != 0;
            Self {
                data,
                key: false,
                ok,
            }
        }
    }
    pub fn hotkey(&mut self, on: bool) -> bool {
        unsafe {
            if self.key == on {
                return true;
            }
            if on {
                self.key =
                    RegisterHotKey(self.data.hWnd, 73, MOD_ALT | MOD_NOREPEAT, VK_SPACE as u32)
                        != 0;
            } else {
                UnregisterHotKey(self.data.hWnd, 73);
                self.key = false
            }
            self.key == on
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            self.hotkey(false);
            Shell_NotifyIconW(NIM_DELETE, &self.data);
            DestroyWindow(self.data.hWnd);
        }
    }
}
pub fn autostart(on: bool) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::*;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    unsafe {
        let mut k = null_mut();
        let e = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run").as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut k,
        );
        if e != 0 {
            return Err(format!("无法设置开机启动 ({e})"));
        }
        let value = wide(format!("\"{}\" --hidden", exe.display()));
        let name = wide("TuckInRust");
        let result = if on {
            RegSetValueExW(
                k,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (2 * value.len()) as u32,
            )
        } else {
            RegDeleteValueW(k, name.as_ptr())
        };
        RegCloseKey(k);
        if result != 0 && (on || result != ERROR_FILE_NOT_FOUND) {
            return Err(format!("无法设置开机启动 ({result})"));
        }
        Ok(())
    }
}
/// Return the volume and stable file index for the object opened by the caller.
pub(crate) fn file_id(file: &std::fs::File) -> Option<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO,
    };
    let handle = file.as_raw_handle();
    let mut id = FILE_ID_INFO::default();
    // Both buffers have the layout requested by the corresponding Windows call.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            std::ptr::from_mut(&mut id).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        ) != 0
    };
    if ok && id.FileId.Identifier != [0; 16] {
        return Some((id.VolumeSerialNumber, id.FileId.Identifier));
    }
    let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(handle, &mut legacy) } != 0;
    let index = (u64::from(legacy.nFileIndexHigh) << 32) | u64::from(legacy.nFileIndexLow);
    (ok && index != 0).then(|| {
        let mut identifier = [0; 16];
        identifier[..8].copy_from_slice(&index.to_le_bytes());
        (u64::from(legacy.dwVolumeSerialNumber), identifier)
    })
}

// Shell parsers expect a DOS path. Accept an extended path from canonicalize
// only if the ordinary spelling resolves to precisely the same file.
fn shell_path(path: &std::path::Path) -> Vec<u16> {
    let text = path.to_string_lossy();
    if let Some(dos) = text.strip_prefix(r"\\?\") {
        if let (Ok(a), Ok(b)) = (std::fs::canonicalize(path), std::fs::canonicalize(dos)) {
            if a == b {
                return wide(dos);
            }
        }
    }
    wide(path)
}

fn recycle_count(path: &std::path::Path) -> Result<i64, String> {
    use std::path::{Component, Prefix};
    use windows::{
        core::PCWSTR,
        Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO},
    };
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err("无效路径".into());
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err("此位置不支持本地回收站".into());
    };
    let volume = wide(format!("{}:\\", letter as char));
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR(volume.as_ptr()), &mut info) }
        .map_err(|e| format!("无法使用该磁盘的回收站 · {e}"))?;
    Ok(info.i64NumItems)
}

#[cfg(test)]
#[test]
#[ignore = "recycles a single generated Windows test file"]
fn recycle_generated() {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    crate::library::tests::fixture(|dir| {
        let path = dir.join("Tuck In 回收站测试样例.txt");
        std::fs::write(&path, b"Tuck In test fixture").unwrap();
        let before = recycle_count(&path).unwrap();
        let result = recycle(0, std::slice::from_ref(&path));
        assert!(result.files_may_have_changed);
        result.result.unwrap();
        assert!(!path.try_exists().unwrap());
        assert!(recycle_count(&path).unwrap() > before);
    });
    unsafe { CoUninitialize() };
}

pub struct ShellResult {
    pub files_may_have_changed: bool,
    pub result: Result<(), String>,
}

pub fn recycle(hwnd: isize, paths: &[PathBuf]) -> ShellResult {
    let mut started = false;
    let result = recycle_inner(hwnd, paths, &mut started);
    ShellResult {
        files_may_have_changed: started,
        result,
    }
}

fn recycle_inner(hwnd: isize, paths: &[PathBuf], started: &mut bool) -> Result<(), String> {
    let mut checked = std::collections::HashSet::new();
    for path in paths {
        if checked.insert(path.components().next()) {
            recycle_count(path)?;
        }
    }
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::HWND,
            System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName,
                FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NORECURSEREPARSE,
                FOF_NO_CONNECTED_ELEMENTS, FOF_WANTNUKEWARNING,
            },
        },
    };
    let mut run = || -> windows::core::Result<bool> {
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            if hwnd != 0 {
                op.SetOwnerWindow(HWND(hwnd as _))?;
            }
            op.SetOperationFlags(
                FOFX_RECYCLEONDELETE
                    | FOFX_ADDUNDORECORD
                    | FOF_ALLOWUNDO
                    | FOF_WANTNUKEWARNING
                    | FOF_NO_CONNECTED_ELEMENTS
                    | FOF_NORECURSEREPARSE,
            )?;
            for path in paths {
                let item: IShellItem =
                    SHCreateItemFromParsingName(PCWSTR(shell_path(path).as_ptr()), None)?;
                op.DeleteItem(&item, None)?;
            }
            // An aborted recycle can already have moved some of the items.
            *started = true;
            op.PerformOperations()?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        }
    };
    if run().map_err(|e| e.to_string())? {
        Ok(())
    } else {
        Err("已取消或部分项目未能回收".into())
    }
}

// The high-level wrapper loses DRAGDROP_S_CANCEL. A zero drop effect alone
// cannot prove cancellation, since a target can perform its own move.
fn drag_result(status: i32) -> ShellResult {
    ShellResult {
        files_may_have_changed: status != DRAGDROP_S_CANCEL,
        result: windows::core::HRESULT(status)
            .ok()
            .map_err(|e| e.to_string()),
    }
}

#[test]
fn only_explicit_shell_cancellation_preserves_the_search_index() {
    let cancelled = drag_result(DRAGDROP_S_CANCEL);
    assert!(cancelled.result.is_ok() && !cancelled.files_may_have_changed);
    for code in [DRAGDROP_S_DROP, S_OK, E_FAIL] {
        let outcome = drag_result(code);
        assert!(outcome.files_may_have_changed);
        assert_eq!(outcome.result.is_err(), code == E_FAIL);
    }
}

pub fn drag(paths: &[PathBuf]) -> ShellResult {
    use windows::{
        core::{Interface, PCWSTR},
        Win32::{
            System::Com::{CoTaskMemFree, IDataObject},
            UI::Shell::{BHID_DataObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName},
        },
    };
    use windows_sys::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_MOVE};
    unsafe {
        let mut list = Vec::new();
        let result = (|| -> windows::core::Result<ShellResult> {
            for path in paths {
                let mut pidl = null_mut();
                SHParseDisplayName(PCWSTR(shell_path(path).as_ptr()), None, &mut pidl, 0, None)?;
                list.push(pidl.cast_const());
            }
            let items = SHCreateShellItemArrayFromIDLists(&list)?;
            let data: IDataObject = items.BindToHandler(None, &BHID_DataObject)?;
            let mut effect = 0;
            // Keep the COM object alive through the synchronous shell call.
            Ok(drag_result(SHDoDragDrop(
                null_mut(),
                data.as_raw(),
                null_mut(),
                DROPEFFECT_COPY | DROPEFFECT_MOVE,
                &mut effect,
            )))
        })();
        for id in list {
            CoTaskMemFree(Some(id.cast()))
        }
        result.unwrap_or_else(|e| ShellResult {
            files_may_have_changed: false,
            result: Err(e.to_string()),
        })
    }
}
