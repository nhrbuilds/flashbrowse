//! The budget ladder: what a caller gets when the whole tree does not fit.
//!
//! `tests/token_budget_ceiling.rs` proves the ceiling holds. This file proves
//! the other half of the fix: that a caller under the ceiling gets content
//! rather than an outline, that the payload says which rung produced it, and
//! that a paged tree loses no line and can be walked to the end with the
//! cursor it reports.
//!
//! Every count here comes from `cl100k_base` (`tiktoken-rs`, MIT, a
//! dev-dependency), the same reference `tests/token_budget_ceiling.rs` uses.
//! No browser and no network: the trees are the recorded fixtures under
//! `tests/fixtures/ax/`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_core::tree::{
    compress, estimate_tokens, render_with_options, BudgetRung, SemanticNode, SnapshotOptions,
    TreeFormat,
};
use tiktoken_rs::CoreBPE;

fn bpe() -> &'static CoreBPE {
    static BPE: OnceLock<CoreBPE> = OnceLock::new();
    BPE.get_or_init(|| tiktoken_rs::cl100k_base().expect("cl100k_base ranks"))
}

fn real_tokens(text: &str) -> usize {
    bpe().encode_ordinary(text).len()
}

struct Recorded {
    name: String,
    source: String,
    nodes: Vec<SemanticNode>,
}

fn fixtures() -> Vec<Recorded> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ax");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).expect("read fixture");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse fixture");
        let source = value
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("(unknown)")
            .to_string();
        let raw: Vec<AXNode> = serde_json::from_value(value["raw_nodes"].clone())
            .unwrap_or_else(|e| panic!("{}: raw_nodes: {e}", path.display()));
        let (nodes, _map) = compress(&raw);
        out.push(Recorded {
            name: path.file_stem().unwrap().to_string_lossy().to_string(),
            source,
            nodes,
        });
    }
    assert!(out.len() >= 10, "the recorded corpus shrank: {}", out.len());
    out
}

fn render(page: &Recorded, nodes: &[SemanticNode], options: &SnapshotOptions) -> String {
    render_with_options("fixture", &page.source, nodes, options, None).text
}

#[test]
fn the_estimator_never_under_counts_a_recorded_page() {
    // The estimator is the thing the ceiling is compared against, so it has to
    // be at or above the real count of every payload the renderer can produce
    // from these pages. Over-counting is the price of that promise, so the
    // test also bounds it: a rung that reported twice the real size would make
    // the budget useless even though it never lied.
    let mut worst_over = 0.0f64;
    for page in fixtures() {
        for options in [
            SnapshotOptions::default(),
            SnapshotOptions {
                format: TreeFormat::Compact,
                ..SnapshotOptions::default()
            },
            SnapshotOptions {
                outline: true,
                ..SnapshotOptions::default()
            },
            SnapshotOptions {
                section: Some(1),
                ..SnapshotOptions::default()
            },
            SnapshotOptions {
                max_depth: Some(2),
                ..SnapshotOptions::default()
            },
        ] {
            let text = render(&page, &page.nodes, &options);
            let real = real_tokens(&text);
            if real == 0 {
                continue;
            }
            let estimate = estimate_tokens(&text);
            assert!(
                estimate >= real,
                "{} ({options:?}): estimated {estimate} tokens for a payload of {real}. \
                 An estimate below the real count is what let a budget through.",
                page.name
            );
            let over = estimate as f64 / real as f64;
            worst_over = worst_over.max(over);
        }
    }
    assert!(
        worst_over <= 1.55,
        "the estimator over-counts a recorded page by {worst_over:.2}x, which spends the \
         caller's budget on nothing"
    );
}

#[test]
fn the_estimator_never_under_counts_a_script() {
    // Characters per token spans an order of magnitude across scripts, and the
    // classes in the cost model are calibrated per script band. Every band
    // gets a page of its own here, because a page written entirely in one
    // script is where a mis-calibrated band shows up.
    let pages: &[(&str, &str)] = &[
        ("english", "The quick brown fox jumps over the lazy dog. "),
        (
            "latin-accented",
            "Le café est déjà ouvert à Zürich, où les élèves étudient. ",
        ),
        (
            "vietnamese",
            "Tiếng Việt là ngôn ngữ chính thức của Việt Nam. ",
        ),
        ("polish", "Zażółć gęślą jaźń. Łódź jest pięknym miastem. "),
        ("greek", "Γειά σου Κόσμε αυτό είναι ένα τεστ. "),
        (
            "cyrillic",
            "Сжатие содержимого страницы важно для языковых моделей. ",
        ),
        ("hebrew", "שלום עולם זה מבחן של תוכן דף. "),
        ("arabic", "مرحبا بالعالم هذا اختبار لمحتوى الصفحة. "),
        ("devanagari", "नमस्ते दुनिया यह एक परीक्षण है। "),
        ("bengali", "হ্যালো বিশ্ব এটি একটি পরীক্ষা। "),
        ("telugu", "హలో వరల్డ్ ఇది ఒక పరీక్ష. "),
        ("tamil", "வணக்கம் உலகம் இது ஒரு சோதனை. "),
        ("malayalam", "ഹലോ വേൾഡ് ഇത് ഒരു പരീക്ഷണമാണ്. "),
        ("sinhala", "හෙලෝ වර්ල්ඩ් මෙය පරීක්ෂණයකි. "),
        ("thai", "สวัสดีชาวโลก นี่คือการทดสอบ. "),
        ("lao", "ສະບາຍດີໂລກ ນີ້ແມ່ນການທົດສອບ. "),
        ("myanmar", "မင်္ဂလာပါကမ္ဘာလောက ဒါက စမ်းသပ်မှုပါ. "),
        ("khmer", "សួស្តីពិភពលោក នេះជាការសាកល្បង. "),
        ("tibetan", "བཀྲ་ཤིས་བདེ་ལེགས། འདི་ནི་བརྟག་དཔྱད་ཅིག་རེད། "),
        ("georgian", "გამარჯობა მსოფლიო ეს ტესტია. "),
        ("armenian", "Բարեւ աշխարհ սա թեստ է. "),
        ("ethiopic", "ሰላም ዓለም ይህ ፈተና ነው. "),
        (
            "cjk",
            "页面内容压缩是一个重要的功能，它可以让大语言模型更好地理解网页结构。",
        ),
        (
            "japanese",
            "ページの内容を圧縮することは、大規模言語モデルにとって重要です。",
        ),
        (
            "korean",
            "페이지 내용 압축은 대규모 언어 모델에 중요합니다. ",
        ),
        ("emoji", "😀🎉🚀🌟🔥💯"),
    ];
    let shapes: &[(&str, &str)] = &[
        ("hex", "a3f9b2c7d1e4f5a6"),
        ("base64", "QWxhZGRpbjpvcGVuIHNlc2FtZQ=="),
        ("urls", "https://example.com/path/to/resource?id=17&page=2"),
        (
            "code",
            "function f(a,b){return a.map(x=>x*2).filter(Boolean).join(',');}",
        ),
        (
            "json",
            "{\"a\":1,\"b\":[true,false,null],\"c\":{\"d\":\"e\"}}",
        ),
        ("numbers", "2026 1234 5 0.5 99.99"),
        ("punctuation", "· · · | | | → ← ≠ ≤ "),
        ("short", "x"),
        // Long letter runs that the tokenizer does not have a merged token
        // for: an all-caps code word (0.45 token per character) and a
        // consonant cluster (0.88). Both used to be charged 0.25 a character,
        // which let a budget through on a page of licence keys or SKUs.
        ("caps-word", "LOREMTOKENA"),
        ("caps-cluster", "KXQZJWPBVNRHT"),
        ("caps-acronym", "RINDFLEISCHETIKETTIERUNG"),
    ];
    let mut worst_over = 0.0f64;
    let mut check = |name: &str, lines: &[String]| {
        let mut nodes = vec![SemanticNode {
            action_id: None,
            inline_refs: Vec::new(),
            role: "main".to_string(),
            name: String::new(),
            extras: Vec::new(),
            level: None,
            node_id: "0".to_string(),
            depth: 0,
        }];
        for (index, line) in lines.iter().enumerate() {
            nodes.push(SemanticNode {
                action_id: Some(u32::try_from(index).unwrap_or(0).saturating_add(1)),
                inline_refs: Vec::new(),
                role: "text".to_string(),
                name: line.clone(),
                extras: Vec::new(),
                level: None,
                node_id: format!("{}", index.saturating_add(1)),
                depth: 1,
            });
        }
        for options in [
            SnapshotOptions::default(),
            SnapshotOptions {
                format: TreeFormat::Compact,
                ..SnapshotOptions::default()
            },
        ] {
            let text =
                render_with_options("script", "https://example.com", &nodes, &options, None).text;
            let real = real_tokens(&text);
            let estimate = estimate_tokens(&text);
            assert!(
                estimate >= real,
                "{name} ({options:?}): estimated {estimate} tokens for {real} real ones"
            );
            worst_over = worst_over.max(estimate as f64 / real as f64);
        }
    };
    for (name, sample) in pages {
        let lines: Vec<String> = (0..40).map(|_| (*sample).to_string()).collect();
        check(name, &lines);
    }
    for (name, sample) in shapes {
        let lines: Vec<String> = (0..60).map(|_| (*sample).to_string()).collect();
        check(name, &lines);
    }
    assert!(
        worst_over <= 2.1,
        "a synthetic page is over-counted by {worst_over:.2}x"
    );
}

#[test]
fn a_payload_names_the_rung_that_produced_it() {
    let mut rungs = 0usize;
    for page in fixtures() {
        let full = render(&page, &page.nodes, &SnapshotOptions::default());
        let real = real_tokens(&full);
        if real < 600 {
            continue;
        }
        let budget = real / 2;
        let options = SnapshotOptions {
            auto_outline_tokens: Some(budget),
            ..SnapshotOptions::default()
        };
        let rendered = render_with_options("fixture", &page.source, &page.nodes, &options, None);
        let got = real_tokens(&rendered.text);
        assert!(
            got <= budget,
            "{}: budget {budget} returned {got} tokens",
            page.name
        );
        let rung = rendered
            .meta
            .truncated_by
            .unwrap_or_else(|| panic!("{}: a shortened payload named no rung", page.name));
        assert_ne!(
            rung,
            BudgetRung::Outline,
            "{}: half a page's budget must buy content, not an outline",
            page.name
        );
        assert!(
            rendered.meta.estimated_tokens >= real,
            "{}: the reported full-tree estimate {} is below the {} real tokens that tree costs",
            page.name,
            rendered.meta.estimated_tokens,
            real
        );
        if rung == BudgetRung::Paged {
            assert!(
                rendered.meta.next_page.is_some(),
                "{}: a page with lines left must report the cursor",
                page.name
            );
            assert!(rendered.meta.truncated);
            assert!(
                rendered.meta.omitted_nodes > 0,
                "{}: a page that left lines out must count them",
                page.name
            );
        } else {
            assert_eq!(
                rendered.meta.omitted_nodes,
                0,
                "{}: a {} rung keeps every line",
                page.name,
                rung.as_str()
            );
            assert!(!rendered.meta.truncated);
            assert_eq!(rendered.meta.next_page, None);
        }
        rungs += 1;
    }
    assert!(rungs >= 5, "too few pages exercised the ladder: {rungs}");
}

#[test]
fn pages_cover_every_line_of_the_tree() {
    let pages = fixtures();
    let page = pages
        .iter()
        .max_by_key(|p| real_tokens(&render(p, &p.nodes, &SnapshotOptions::default())))
        .expect("a fixture");
    let full_options = SnapshotOptions {
        format: TreeFormat::Compact,
        ..SnapshotOptions::default()
    };
    let full = render(page, &page.nodes, &full_options);
    let full_lines: Vec<&str> = full.lines().skip(1).collect();
    let real = real_tokens(&full);
    let budget = real / 3;
    assert!(full_lines.len() > 50, "{0} is too small to page", page.name);

    let mut cursor = 1usize;
    let mut seen: Vec<String> = Vec::new();
    let mut pages_walked = 0usize;
    loop {
        let options = SnapshotOptions {
            format: TreeFormat::Compact,
            auto_outline_tokens: Some(budget),
            page: Some(cursor),
            ..SnapshotOptions::default()
        };
        let rendered = render_with_options("fixture", &page.source, &page.nodes, &options, None);
        assert!(
            real_tokens(&rendered.text) <= budget,
            "{}: page {pages_walked} at cursor {cursor} is over budget",
            page.name
        );
        let body: Vec<String> = rendered
            .text
            .lines()
            .filter(|line| !line.starts_with("# fb2 |") && !line.starts_with("... paged:"))
            .map(|line| line.to_string())
            .collect();
        assert!(
            !body.is_empty(),
            "{}: page {pages_walked} is empty",
            page.name
        );
        seen.extend(body);
        pages_walked += 1;
        match rendered.meta.next_page {
            Some(next) => {
                assert!(next > cursor, "{}: the cursor did not advance", page.name);
                cursor = next;
            }
            None => break,
        }
        assert!(
            pages_walked < 500,
            "{}: paging did not terminate",
            page.name
        );
    }
    assert!(pages_walked > 1, "{}: no page turned over", page.name);
    // Nothing lost: every line of the full tree appears in some page. Nothing
    // invented: every line a page shows comes from that tree. Ancestor lines
    // may repeat on a page whose body starts deep in the tree, which is the
    // context the page carries on purpose.
    for line in &full_lines {
        assert!(
            seen.iter().any(|seen| seen == line),
            "{}: the line {line:?} is in no page",
            page.name
        );
    }
    for line in &seen {
        assert!(
            full_lines.contains(&line.as_str()),
            "{}: a page invented the line {line:?}",
            page.name
        );
    }
}

/// A page big enough to have a meaningful budget: the largest fixture, tiled.
fn big_page(page: &Recorded, minimum_real_tokens: usize) -> (Vec<SemanticNode>, usize) {
    let mut copies = 1usize;
    loop {
        let nodes = tile(&page.nodes, copies);
        let text = render(page, &nodes, &SnapshotOptions::default());
        let real = real_tokens(&text);
        if real >= minimum_real_tokens || copies >= 32 {
            return (nodes, real);
        }
        copies = copies.saturating_add(1);
    }
}

/// `copies` repetitions of a tree, with unique action ids.
fn tile(nodes: &[SemanticNode], copies: usize) -> Vec<SemanticNode> {
    let mut out: Vec<SemanticNode> = Vec::with_capacity(nodes.len().saturating_mul(copies));
    let mut next = 1u32;
    for _ in 0..copies {
        for node in nodes {
            let mut copy = node.clone();
            copy.action_id = node.action_id.map(|_| {
                let id = next;
                next = next.saturating_add(1);
                id
            });
            copy.inline_refs.clear();
            out.push(copy);
        }
    }
    out
}

#[test]
fn a_large_tree_is_paged_and_not_outlined() {
    // The measurement the fix is judged on: on a page whose full render is
    // about 43,000 tokens, a budget of 35,000 used to return a 2,593-token
    // outline. It now has to return a large fraction of the lines, and the
    // real count still has to sit under the ceiling.
    let pages = fixtures();
    let largest = pages
        .iter()
        .max_by_key(|p| p.nodes.len())
        .expect("a fixture");
    let (nodes, real) = big_page(largest, 40_000);
    assert!(
        real >= 40_000,
        "{}: the tiled page is only {real} tokens",
        largest.name
    );
    let total_lines = render(largest, &nodes, &SnapshotOptions::default())
        .lines()
        .count();
    for budget in [20_000usize, 32_251, 35_000, 40_000] {
        let options = SnapshotOptions {
            auto_outline_tokens: Some(budget),
            ..SnapshotOptions::default()
        };
        let rendered = render_with_options("fixture", &largest.source, &nodes, &options, None);
        let got = real_tokens(&rendered.text);
        assert!(
            got <= budget,
            "budget {budget} returned {got} tokens on a {real}-token tree"
        );
        if budget < real {
            let rung = rendered.meta.truncated_by.expect("a shortened payload");
            assert_ne!(
                rung,
                BudgetRung::Outline,
                "budget {budget} answered with an outline"
            );
            let delivered = rendered.text.lines().count();
            assert!(
                delivered * 10 >= total_lines * 4,
                "budget {budget} of {real} delivered {delivered} of {total_lines} lines"
            );
            assert!(rendered.meta.next_page.is_some());
        } else {
            assert!(rendered.meta.truncated_by.is_none());
        }
    }
}

#[test]
fn a_page_of_caps_codes_stays_inside_its_budget() {
    // Sixty links named from all-caps code words: the payload that used to be
    // estimated at 726 tokens against 853 real ones, so a budget of 776
    // returned the whole tree at 109 percent of its ceiling with nothing in
    // the payload saying so.
    let words = ["KXQZJWPB", "VNRHTDMS", "QWZJKXVB", "MNBVCXZL", "PLOKIJUH"];
    let mut nodes = vec![SemanticNode {
        action_id: None,
        inline_refs: Vec::new(),
        role: "main".to_string(),
        name: String::new(),
        extras: Vec::new(),
        level: None,
        node_id: "0".to_string(),
        depth: 0,
    }];
    for index in 0..60u32 {
        let code = format!(
            "{}-{}-{}",
            words[index as usize % words.len()],
            words[(index as usize + 2) % words.len()],
            words[(index as usize + 4) % words.len()]
        );
        nodes.push(SemanticNode {
            action_id: Some(index + 1),
            inline_refs: Vec::new(),
            role: "link".to_string(),
            name: format!("Licence key {code}"),
            extras: Vec::new(),
            level: None,
            node_id: format!("{}", index + 1),
            depth: 1,
        });
    }
    let options = SnapshotOptions::default();
    let full = render_with_options("caps", "https://example.com", &nodes, &options, None).text;
    let real = real_tokens(&full);
    let estimate = estimate_tokens(&full);
    assert!(
        estimate >= real,
        "the estimate {estimate} is below the {real} real tokens of a caps page"
    );
    for budget in [estimate, estimate / 2] {
        let options = SnapshotOptions {
            auto_outline_tokens: Some(budget),
            ..SnapshotOptions::default()
        };
        let rendered = render_with_options("caps", "https://example.com", &nodes, &options, None);
        let got = real_tokens(&rendered.text);
        assert!(
            got <= budget,
            "a budget of {budget} returned {got} real tokens"
        );
    }
}
