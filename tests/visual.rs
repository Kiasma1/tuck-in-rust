//! Private-desktop test. The renderer captures only its own RGBA output.
//! With the optional upstream baseline this also reports per-panel pixel errors.
use image::GenericImageView;
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "../src/visual_cases.rs"]
mod visual_cases;
use visual_cases::CASES;

fn scenes_match(events: &str) -> bool {
    events
        .lines()
        .map(|line| line.split_whitespace().next())
        .eq(CASES.map(Some))
}

#[test]
fn visual_scenes_are_distinct_and_events_must_be_complete_and_ordered() {
    let mut names = CASES;
    assert_eq!(
        names
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        44
    );
    assert!(scenes_match(&names.join("\n")));
    assert!(!scenes_match(&names[1..].join("\n")));
    names.swap(0, 1);
    assert!(!scenes_match(&names.join("\n")));
    names[1] = names[0];
    assert!(!scenes_match(&names.join("\n")));
}

fn check_restored_samples(dir: &Path) {
    let data = dir.join("data");
    for sample in [
        "Desktop/demo.txt",
        "Desktop/.keep",
        "PublicDesktop/Player.lnk",
        "PublicDesktop/Guide.jpg",
    ] {
        assert!(
            data.join(sample).is_file(),
            "missing sample after restore: {sample}"
        );
    }
    assert!(
        !data.join("Desktop/changed.txt").try_exists().unwrap(),
        "restore unexpectedly recreated the sample removed after confirmation"
    );
}

fn check_panel(name: &str, panel: &image::RgbImage, previous: &[(&str, image::RgbImage)]) {
    // Require foreground detail and ignore small differences such as a blinking caret.
    let bright = panel
        .pixels()
        .filter(|p| p.0.iter().any(|v| *v >= 128))
        .count();
    let pixels = (panel.width() * panel.height()) as usize;
    assert!(
        bright >= 64 && pixels - bright >= 64,
        "{name} has no visible foreground/background contrast"
    );
    for (other, prior) in previous {
        let changed = panel
            .pixels()
            .zip(prior.pixels())
            .filter(|(a, b)| (0..3).any(|i| a[i].abs_diff(b[i]) > 20))
            .take(32)
            .count();
        assert_eq!(changed, 32, "{name} and {other} look identical");
    }
}

// A transparent, topmost window still covers the user's desktop if simply
// launched minimised. Bind the child to a fresh non-input desktop before its
// first window exists. Fail closed if the private desktop is unavailable.
fn run_isolated(app: PathBuf, dir: &Path) {
    use std::{ffi::c_void, io, os::windows::ffi::OsStrExt, ptr::null};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            CreateProcessW, GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
            CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
        },
    };
    // Two test-only user32 imports. Only null device, mode and security are used.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateDesktopW(
            name: *const u16,
            device: *const u16,
            mode: *const c_void,
            flags: u32,
            access: u32,
            security: *const c_void,
        ) -> *mut c_void;
        fn CloseDesktop(desktop: *mut c_void) -> i32;
    }
    let app = fs::canonicalize(app).expect("test executable");
    let path = app.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let mut cmd = std::ffi::OsString::from("\"");
    cmd.push(&app);
    cmd.push("\" --check-ui \"");
    cmd.push(dir);
    cmd.push("\"");
    let mut args = cmd.encode_wide().chain([0]).collect::<Vec<_>>();
    let name = format!(
        "TuckInTest-{}-{}\0",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let desk = name.encode_utf16().collect::<Vec<_>>();
    let mut full = format!("WinSta0\\{name}")
        .encode_utf16()
        .collect::<Vec<_>>();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: full.as_mut_ptr(),
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // No DESKTOP_SWITCHDESKTOP, global input, viewer or inherited handles.
    const ACCESS: u32 = 0x01 | 0x02 | 0x04 | 0x40 | 0x80;
    // SAFETY: all native strings stay live and NUL-terminated, Windows receives
    // distinct writable buffers. Only handles created here are closed.
    unsafe {
        let desktop = CreateDesktopW(desk.as_ptr(), null(), null(), 0, ACCESS, null());
        assert!(
            !desktop.is_null(),
            "private desktop: {}",
            io::Error::last_os_error()
        );
        if CreateProcessW(
            path.as_ptr(),
            args.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &startup,
            &mut process,
        ) == 0
        {
            let err = io::Error::last_os_error();
            CloseDesktop(desktop);
            panic!("private test process: {err}");
        }
        CloseHandle(process.hThread);
        let wait = WaitForSingleObject(process.hProcess, 180_000);
        if wait == WAIT_TIMEOUT {
            TerminateProcess(process.hProcess, 1);
            WaitForSingleObject(process.hProcess, 10_000);
        }
        let mut code = 1;
        let read = GetExitCodeProcess(process.hProcess, &mut code);
        CloseHandle(process.hProcess);
        let closed = CloseDesktop(desktop);
        assert_eq!(wait, WAIT_OBJECT_0, "private desktop test stalled");
        assert_ne!(read, 0);
        assert_eq!(code, 0, "isolated renderer failed");
        assert_ne!(closed, 0, "private desktop close failed");
    }
}

#[test]
#[ignore = "requires Windows with Direct3D 11"]
fn visual_check() {
    let app = env::var_os("TUCK_IN_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_tuck-in").into());
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "ui-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis()
        ));
    println!("Images {}", dir.display());
    run_isolated(app, &dir);
    let events = fs::read_to_string(dir.join("events.txt")).unwrap();
    println!("{events}");
    let note = fs::read_to_string(dir.join("data/notes.json")).expect("saved note");
    assert!(
        note.contains("周四计划") && note.contains("去海边看日出"),
        "{note}"
    );
    assert!(
        scenes_match(&events),
        "missing or misordered scene: {events}"
    );
    check_restored_samples(&dir);
    assert!(fs::read_to_string(dir.join("data/重要/山谷旅行.html"))
        .unwrap()
        .contains("TRAVEL JOURNAL"));
    for (filename, contents) in [
        ("内部拖动.txt", "inside drag"),
        ("外部拖动.txt", "outside drag"),
    ] {
        assert_eq!(
            fs::read_to_string(dir.join("data/悬停测试/重要/子文件夹").join(filename)).unwrap(),
            contents
        );
    }
    assert!(dir.join("data/悬停测试/重要/项目素材").is_dir());
    assert!(dir.join("data/悬停测试/重要/子文件夹/子目录备份").is_dir());
    assert!(!dir.join("data/悬停测试/重要/子目录备份").exists());
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("data/library.json")).unwrap()).unwrap();
    let marks = saved["file_colors"]
        .as_object()
        .expect("saved independent colors");
    assert!(marks
        .iter()
        .any(|(path, color)| path.ends_with("红色样例.txt") && color == "red"));
    assert!(marks
        .iter()
        .any(|(path, color)| path.ends_with("蓝色样例.txt") && color == "blue"));
    let items = saved["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        15,
        "drag fixtures must retain the classified library"
    );
    assert!(!items.iter().any(|item| item["path"]
        .as_str()
        .unwrap()
        .ends_with("空白静态预览.html")));
    assert_eq!(items.iter().filter(|item| item["tag"] == "稿件").count(), 4);
    assert!(items.iter().any(
        |item| item["path"].as_str().unwrap().ends_with("山谷旅行.html")
            && item["tag"] == "文档资料"
    ));
    let mut panels = Vec::new();
    for (name, line) in CASES.into_iter().zip(events.lines()) {
        let mut fields = line.split_whitespace().skip(1);
        assert_eq!(fields.next(), Some("OK"), "{line}");
        assert!(fields.clone().any(|s| s == "pass=true"), "{line}");
        let image = image::open(dir.join(format!("{name}.png")))
            .unwrap_or_else(|error| panic!("{name}.png: {error}"));
        let (width, height) = image.dimensions();
        let size = format!("{width}x{height}");
        assert!(fields.any(|s| s == size), "{name}.png is {size}: {line}");
        if name.starts_with("notes-") {
            if width >= 1280 && height >= 820 {
                image
                    .crop_imm(0, 0, 1280, 820)
                    .save(dir.join(format!("{name}-canvas.png")))
                    .unwrap();
            }
            let (surface, note) = match name {
                "notes-sky" => ([248, 250, 255], [255, 240, 185]),
                "notes-graphite" => ([31, 32, 36], [70, 62, 44]),
                "notes-tea" => ([248, 246, 237], [249, 237, 196]),
                "notes-dusk" => ([36, 35, 60], [81, 64, 68]),
                _ => unreachable!(),
            };
            for role in [surface, note] {
                assert!(
                    image
                        .pixels()
                        .filter(|(_, _, p)| (0..3).all(|k| p[k].abs_diff(role[k]) <= 2))
                        .take(800)
                        .count()
                        >= 800,
                    "{name} missing {role:?}"
                );
            }
        }
        if (width, height) != (2560, 1392) {
            continue;
        }
        let (x, y, w, h) = match name {
            "drawer" => (14, 21, 266, 1350),
            "calendar" | "notes-sky" | "notes-graphite" | "notes-tea" | "notes-dusk" => {
                (298, 21, 916, 1350)
            }
            "settings" => (298, 21, 916, 1350),
            "settings-rules" => (870, 276, 820, 840),
            "files" => (0, 0, 1400, 592),
            "rule-scan" | "rule-edit" => (964, 426, 632, 540),
            "web-blank" | "mapped-file-colors" => (298, 21, 916, 265),
            "quick-web-blank" => (820, 356, 920, 680),
            "organize" | "shared" | "report" | "restored" => (960, 404, 640, 584),
            _ => continue,
        };
        let roi = image.crop_imm(x, y, w, h).to_rgb8();
        roi.save(dir.join(format!("{name}-panel.png"))).unwrap();
        if matches!(name, "organize" | "shared" | "report" | "restored") {
            check_panel(name, &roi, &panels);
            panels.push((name, roi));
            continue;
        }
        // All eight presets and the new custom rule should fit in the same
        // viewport after scrolling the outer settings page. Allow for scroll easing.
        if name == "settings-rules" {
            let mut y = 56;
            for color in [
                [99, 102, 241],
                [250, 204, 21],
                [14, 165, 233],
                [20, 184, 166],
                [34, 197, 94],
                [249, 115, 22],
                [239, 68, 68],
                [168, 85, 247],
                [236, 72, 153],
            ] {
                y = (y..h - 54)
                    .find(|&line| roi.get_pixel(48, line).0 == color)
                    .unwrap_or_else(|| {
                        panic!("rule marker {color:?} is outside the settings body")
                    })
                    + 1;
            }
        }
        if name == "mapped-file-colors" {
            for rgb in [[239, 100, 110], [91, 167, 251]] {
                assert!(
                    roi.pixels().any(|pixel| pixel.0 == rgb),
                    "missing file mark {rgb:?}"
                );
            }
        }
        if name == "drawer" {
            for (i, rgb) in [
                [99, 102, 241],
                [250, 204, 21],
                [14, 165, 233],
                [20, 184, 166],
                [34, 197, 94],
                [249, 115, 22],
                [239, 68, 68],
                [168, 85, 247],
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(
                    roi.get_pixel(33, 312 + 36 * i as u32).0,
                    rgb,
                    "tag {i} center"
                );
            }
        }
        let base = Path::new("target/baseline").join(format!("{name}.png"));
        if !base.is_file() {
            continue;
        }
        let original = image::open(base).unwrap();
        if original.dimensions() != image.dimensions() {
            continue;
        }
        let baseline = original.crop_imm(x, y, w, h).to_rgb8();
        let mut diff = 0u64;
        let mut changed = 0;
        for (a, b) in roi.pixels().zip(baseline.pixels()) {
            let d = [0, 1, 2].map(|i| a[i].abs_diff(b[i]));
            diff += d.iter().map(|v| *v as u64).sum::<u64>();
            if d.into_iter().any(|n| n > 20) {
                changed += 1;
            }
        }
        let pixels = (w * h) as f64;
        println!(
            "{name} mean channel error {:.3}/255; pixels with channel error >20: {:.2}%",
            diff as f64 / (3. * pixels),
            100. * changed as f64 / pixels
        );
        let mut pair = image::RgbImage::new(w * 2, h);
        image::imageops::replace(&mut pair, &baseline, 0, 0);
        image::imageops::replace(&mut pair, &roi, i64::from(w), 0);
        pair.save(dir.join(format!("{name}-comparison.png")))
            .unwrap();
    }
}
