//! Generated local index for release-mode regression checks. No desktop access.
use super::*;
use std::{hint::black_box, time::Instant};

fn measure(label: &str, rounds: usize, mut op: impl FnMut() -> usize) {
    let expected = op();
    let mut times = Vec::new();
    for _ in 0..rounds {
        let start = Instant::now();
        let n = black_box(op());
        times.push(start.elapsed().as_nanos());
        assert_eq!(n, expected);
    }
    times.sort_unstable();
    println!(
        "{label} count={expected} p50_ns={} p95_ns={}",
        times[rounds / 2],
        times[rounds * 95 / 100]
    );
}

#[test]
#[ignore = "generated 420k-entry search benchmark"]
fn bench_search() {
    crate::library::tests::fixture(|base| {
        let mut search = Search::new(base);
        let mut dirs = Vec::new();
        for d in 0..420 {
            let path = base.join(format!("batch-{d:03}"));
            let mut entries = Vec::new();
            for e in 0..1000 {
                let id = d * 1000 + e;
                let name = if id < 300 {
                    format!("report-{e:03}.pdf")
                } else if id % 21171 == 0 {
                    format!("洛阳-珐琅-设计图-{id:06}.png")
                } else if id == 279461 {
                    "Kestrel-Ridge.pdf".to_owned()
                } else {
                    format!(
                        "report-{d:03}-{:08x}-年度资料.{}",
                        (id as u32).wrapping_mul(2654435761),
                        ["pdf", "docx", "txt", "jpg", "psd", "rs", "zip", "flac"][e % 8]
                    )
                };
                // Only materialise potential winners. Keep all filesystem probes in the timed call.
                if id < 300 || id % 21171 == 0 || id == 279461 {
                    fs::create_dir_all(&path).unwrap();
                    fs::write(path.join(&name), []).unwrap();
                }
                entries.push(Entry {
                    name,
                    size: 0,
                    modified: id as u64,
                    folder: false,
                    key: String::new(),
                    kind: "",
                });
            }
            dirs.push(Directory {
                path,
                entries,
                key: String::new(),
            });
        }
        let start = Instant::now();
        for dir in &mut dirs {
            dir.prepare()
        }
        search.dirs = dirs.into_iter().map(Arc::new).collect();
        search.count = MAX_FILES;
        search.index = Postings::build(&search.dirs);
        println!("prepare_ns={}", start.elapsed().as_nanos());
        for (label, q, count) in [
            ("specific", "Kestrel-Ridge", 1),
            ("unicode", "珐琅 设计图", 19),
            ("miss", "unseen-2026", 0),
            ("popular", "report", 300),
            ("path", "batch-279/Kestrel", 1),
        ] {
            let result = search.query(q, "全部");
            assert_eq!(result.len(), count, "{label}");
            measure(label, 31, || {
                search.previous.take();
                let actual = search.query(black_box(q), "全部");
                assert!(actual
                    .iter()
                    .map(|i| &i.path)
                    .eq(result.iter().map(|i| &i.path)));
                actual.len()
            });
        }
        measure("typing", 15, || {
            ["k", "ke", "kes", "kest", "kestr", "kestre", "kestrel"]
                .iter()
                .map(|q| search.query(black_box(q), "全部").len())
                .sum()
        });
        measure("repeat", 101, || {
            search.query(black_box("kestrel"), "全部").len()
        });
    })
}
