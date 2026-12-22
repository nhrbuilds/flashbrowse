//! The estimator's documented bound, checked over every recorded rendered
//! tree in `tests/expected_trees` (chrome and firefox, text and compact).
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use flashbrowse_core::tree::estimate_tokens;
use tiktoken_rs::CoreBPE;

fn bpe() -> &'static CoreBPE {
    static BPE: OnceLock<CoreBPE> = OnceLock::new();
    BPE.get_or_init(|| tiktoken_rs::cl100k_base().expect("cl100k_base ranks"))
}

fn trees() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/expected_trees");
    let mut out = Vec::new();
    for engine in ["chrome", "firefox"] {
        for grammar in ["text", "compact"] {
            let dir = root.join(engine).join(grammar);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "txt") {
                    out.push(path);
                }
            }
        }
    }
    out.sort();
    out
}

#[test]
fn the_estimator_never_under_counts_a_recorded_tree() {
    let trees = trees();
    assert!(trees.len() >= 100, "corpus shrank: {}", trees.len());
    let mut under = Vec::new();
    let mut worst_over = 0.0f64;
    let mut worst_over_name = String::new();
    for path in &trees {
        let text = std::fs::read_to_string(path).expect("read tree");
        let real = bpe().encode_ordinary(&text).len();
        if real == 0 {
            continue;
        }
        let estimate = estimate_tokens(&text);
        if estimate < real {
            under.push(format!(
                "{}: {estimate} estimated for {real} real ({:.2}x)",
                path.display(),
                estimate as f64 / real as f64
            ));
        }
        let over = estimate as f64 / real as f64;
        if over > worst_over {
            worst_over = over;
            worst_over_name = path.display().to_string();
        }
    }
    assert!(
        under.is_empty(),
        "{} of {} recorded trees are under-counted:\n{}",
        under.len(),
        trees.len(),
        under.join("\n")
    );
    // Over-counting is the price of never under-counting, and the dearest
    // cases here are pages written in a non-Latin script, where a band
    // charges the dearest script it holds. A payload of ordinary prose stays
    // far below this.
    assert!(
        worst_over <= 2.3,
        "the estimator over-counts {worst_over_name} by {worst_over:.2}x"
    );
}

#[test]
fn report_ratios() {
    let mut rows: Vec<(f64, String, usize, usize)> = Vec::new();
    for path in trees() {
        let text = std::fs::read_to_string(&path).expect("read");
        let real = bpe().encode_ordinary(&text).len();
        if real == 0 {
            continue;
        }
        let est = estimate_tokens(&text);
        rows.push((
            est as f64 / real as f64,
            path.file_name().unwrap().to_string_lossy().to_string(),
            est,
            real,
        ));
    }
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    for row in rows.iter().take(6) {
        println!("{:.2}x {} est {} real {}", row.0, row.1, row.2, row.3);
    }
    println!("--- lowest ---");
    for row in rows.iter().rev().take(3) {
        println!("{:.2}x {} est {} real {}", row.0, row.1, row.2, row.3);
    }
}
