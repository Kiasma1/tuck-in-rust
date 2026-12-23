//! Interactive-desktop test. The renderer captures only its own RGBA output.
//! With the optional upstream baseline this also reports per-panel pixel errors.
use image::GenericImageView;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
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
        37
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

#[test]
#[ignore = "requires a Windows desktop with OpenGL"]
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
    let code = Command::new(app)
        .arg("--check-ui")
        .arg(&dir)
        .status()
        .unwrap();
    assert!(code.success());
    let events = fs::read_to_string(dir.join("events.txt")).unwrap();
    println!("{events}");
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
        if (width, height) != (2560, 1392) {
            continue;
        }
        let (x, y, w, h) = match name {
            "drawer" => (10, 14, 274, 1364),
            "calendar" => (306, 22, 1080, 1348),
            "settings" | "settings-rules" => (870, 276, 820, 840),
            "files" => (0, 0, 1400, 592),
            "rule-scan" | "rule-edit" => (964, 426, 632, 540),
            "web-blank" | "mapped-file-colors" => (306, 22, 1080, 265),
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
                    roi.get_pixel(28, 290 + 41 * i as u32).0,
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
