//! 数据守护 · 补词性提案件与种子一致。
//!
//! 种子里 `source = 'ai-annotated-2026-11-29'` 的行是逐词标注补进去的词性，没有语料
//! 可以重建，提案件 pos_props.json 是它唯一的事实源。本文件钉两件事：
//! 1. 这些行自身合法：位图只含 13 个粗类位且非 0；主词性是可标注的粗类代号且其位
//!    在位图里；单类词的分布串为空，多类词的分布串以主词性开头；
//! 2. 提案件与种子逐条一致（词集合、位图、主词性），防只改了一边。
//!
//! 唯一允许的差异是黑名单：黑名单只当清理指令，投种子时把被拉黑的词连同
//! 它的词性行一起删掉。所以提案件里有、黑名单里
//! 有的词，种子可以没有这一行；但它若还在种子里，就必须与提案件一致，而且整词既已删除，
//! 词性行不能单独留下。提案件是历史记录，不随拉黑改动。
//!
//! 副本一律走 seed_copy。提案件是仓库相对路径，与种子必须同一颗提交入库。

use super::*;
use alloc::format;
use std::collections::BTreeSet;

/// 可标注的粗类代号 → 位值。与提案件生成工具的 `ALLOWED` / `BITS` 同值。
const CLASSES: &[(&str, i64)] = &[
    ("n", 1),
    ("v", 2),
    ("a", 4),
    ("d", 8),
    ("r", 16),
    ("m", 32),
    ("t", 64),
    ("f", 128),
    ("p", 256),
    ("c", 512),
    ("u", 1024),
];
/// 13 个粗类位的全集（n … x）。
const KNOWN_MASK: i64 = (1 << 13) - 1;
const SOURCE: &str = "ai-annotated-2026-11-29";
const PROPS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../docs/audits/2026-11-29-pos-supplement/pos_props.json"
);

fn class_bit(code: &str) -> Option<i64> {
    CLASSES.iter().find(|(c, _)| *c == code).map(|(_, b)| *b)
}

/// 种子里本轮标注的行：(词, 位图, 主词性, 分布串)。
fn annotated_rows(db: &str) -> Vec<(String, i64, String, String)> {
    let conn = rusqlite::Connection::open(db).expect("open seed copy");
    let mut stmt = conn
        .prepare(
            "SELECT word, pos_mask, pos_dominant, pos_counts FROM x1dict_pos \
             WHERE source = ?1 ORDER BY word",
        )
        .expect("prepare");
    stmt.query_map([SOURCE], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })
    .expect("query")
    .map(|r| r.expect("row"))
    .collect()
}

/// 解析 pos_props.json 的 `[[词, "主类+兼类"], ...]`。
/// 文件由提案件生成工具生成（`json.dumps(indent=1)`）：每个字符串独占一行，
/// 依次是 词、词性、词、词性……crate 没有 JSON 库，按行取带引号的字符串即可。
fn parse_props(text: &str) -> Vec<(String, String)> {
    let mut strings: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('"') || line.starts_with("\"props\"") {
            continue; // 括号行、以及顶层的 "props" 键
        }
        let end = line.rmatch_indices('"').next().expect("闭引号").0;
        strings.push(line[1..end].to_owned());
    }
    assert!(
        strings.len().is_multiple_of(2),
        "提案件字符串数应为偶数：{}",
        strings.len()
    );
    strings
        .chunks(2)
        .map(|p| (p[0].clone(), p[1].clone()))
        .collect()
}

/// 学习层黑名单文件里的词：`x1core/assets/learning/` 下每台机器一份，加 `bootstrap/` 一份
/// （并集）。格式：首行表头，每行「词<TAB>时间戳」，单元格
/// 里的反斜杠转义（`\\` `\t` `\n` `\r`）——真制表符只会出现在列之间。
fn banned_texts() -> BTreeSet<String> {
    let learning = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("x1core")
        .join("assets")
        .join("learning");
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(machines) = std::fs::read_dir(learning.join("machines")) {
        for entry in machines.flatten() {
            files.push(entry.path().join("user_blacklist.tsv"));
        }
    }
    files.push(learning.join("bootstrap").join("user_blacklist.tsv"));
    let mut out = BTreeSet::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let cell = line.trim_end_matches('\r').split('\t').next().unwrap_or("");
            if !cell.is_empty() {
                out.insert(unescape_cell(cell));
            }
        }
    }
    assert!(
        !out.is_empty(),
        "读不到学习层的黑名单文件：{}",
        learning.display()
    );
    out
}

/// 黑名单单元格反转义：反斜杠加 t / n / r 还原成控制字符，其余取下一个字符本身。
fn unescape_cell(cell: &str) -> String {
    let mut out = String::new();
    let mut chars = cell.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

#[test]
fn test_annotated_rows_well_formed() {
    let db = super::tests_query::seed_copy("pos_supplement");
    let rows = annotated_rows(&db);
    assert!(
        !rows.is_empty(),
        "种子里没有 {SOURCE} 行：补词性还没落种子，或落种子时 source 写错"
    );
    for (word, mask, dominant, counts) in &rows {
        assert_ne!(*mask, 0, "{word}: 位图为 0");
        assert_eq!(mask & !KNOWN_MASK, 0, "{word}: 位图含未知位 {mask:#x}");
        let bit = class_bit(dominant)
            .unwrap_or_else(|| panic!("{word}: 主词性 {dominant} 不是可标注的粗类代号"));
        assert_ne!(
            mask & bit,
            0,
            "{word}: 主词性 {dominant} 的位不在位图里 {mask:#x}"
        );
        if mask & (mask - 1) == 0 {
            assert!(
                counts.is_empty(),
                "{word}: 单类词的分布串应为空，实际 {counts:?}"
            );
        } else {
            let head = format!("{dominant}:");
            assert!(
                counts.starts_with(&head),
                "{word}: 分布串应以主词性开头，实际 {counts:?}"
            );
        }
    }
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_props_file_matches_seed() {
    if !std::path::Path::new(PROPS_PATH).exists() {
        eprintln!("跳过：提案件 pos_props.json 不在本仓库中");
        return;
    }
    let db = super::tests_query::seed_copy("pos_supplement_props");
    let text = std::fs::read_to_string(PROPS_PATH).expect("读不到提案件 pos_props.json");
    let props = parse_props(&text);
    assert!(!props.is_empty(), "提案件为空");

    let mut want: std::collections::BTreeMap<&str, (i64, &str)> = std::collections::BTreeMap::new();
    for (word, tags) in &props {
        let mut primary = "";
        let mut mask = 0i64;
        for (i, code) in tags.split('+').enumerate() {
            let bit = class_bit(code)
                .unwrap_or_else(|| panic!("{word}: 词性 {code} 不是可标注的粗类代号"));
            if i == 0 {
                primary = code;
            }
            mask |= bit;
        }
        assert!(
            want.insert(word.as_str(), (mask, primary)).is_none(),
            "提案件里重复的词：{word}"
        );
    }

    let got: std::collections::BTreeMap<String, (i64, String)> = annotated_rows(&db)
        .into_iter()
        .map(|(w, m, d, _)| (w, (m, d)))
        .collect();
    let banned = banned_texts();
    let banned_in_props: Vec<&str> = want
        .keys()
        .filter(|w| banned.contains(**w))
        .copied()
        .collect();
    assert_eq!(
        got.len(),
        want.len() - banned_in_props.len(),
        "提案件 {} 条（其中拉黑 {} 条），种子 {} 行",
        want.len(),
        banned_in_props.len(),
        got.len()
    );
    for (word, (mask, primary)) in &want {
        let Some((m, d)) = got.get(*word) else {
            assert!(banned.contains(*word), "提案件有、种子缺：{word}");
            continue; // 被拉黑的词：整词与词性行一起清掉
        };
        assert_eq!(
            (*m, d.as_str()),
            (*mask, *primary),
            "{word}: 种子 ({m:#x}, {d}) 与提案件 ({mask:#x}, {primary}) 不一致"
        );
    }
    // 黑名单只当清理指令：整词已经不在词库里的，词性行不能单独留下。
    let words: BTreeSet<String> = {
        let conn = rusqlite::Connection::open(&db).expect("open seed copy");
        let mut stmt = conn
            .prepare("SELECT simplified FROM x1dict_words")
            .expect("prepare");
        stmt.query_map([], |r| r.get::<_, String>(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect()
    };
    for word in &banned_in_props {
        if !words.contains(*word) {
            assert!(
                !got.contains_key(*word),
                "{word}: 已拉黑、整词已删，种子里还有它的词性行"
            );
        }
    }
    super::tests_query::seed_copy_cleanup(&db);
}
