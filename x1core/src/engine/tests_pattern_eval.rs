//! 框架类评测：补 6653 句整句评测的盲区。
//!
//! 6653 句里没有「一X就」「X吗」「数+量」这类框架输入，规则表/词性/词频对这些形态的
//! 效果在评测基线里看不见。本测试单独读 `assets/eval/pattern_cases.tsv`（不进 full 基线），
//! 按类别报命中数——测量测试，只打印不 assert 阈值（同 eval_baseline 口径）。
//!
//! 副本一律走 seed_copy。

use super::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use std::collections::BTreeMap;

const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/eval/pattern_cases.tsv");

#[test]
fn pattern_cases_eval() {
    let db = super::tests_query::seed_copy("pattern_eval");
    let mut engine = Engine::new_with_db(&db).expect("engine");
    let text = std::fs::read_to_string(CASES).expect("读不到 assets/eval/pattern_cases.tsv");
    let mut by_cat: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut fails: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 3, "行应为 3 列：{line}");
        let (cat, input, expected) = (cols[0], cols[1], cols[2]);
        engine.clear_context();
        let top = engine
            .process(input)
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        let entry = by_cat.entry(cat.to_owned()).or_insert((0, 0));
        entry.1 += 1;
        if top == expected {
            entry.0 += 1;
        } else if fails.len() < 40 {
            fails.push(format!("[{cat}] {input} 期望「{expected}」实际「{top}」"));
        }
    }
    let mut hit = 0u32;
    let mut all = 0u32;
    for (cat, (h, n)) in &by_cat {
        hit += *h;
        all += *n;
        println!("[pattern_eval] {cat}: {h}/{n}");
    }
    println!("[pattern_eval] 合计 {hit}/{all}");
    for f in &fails {
        println!("  失败 {f}");
    }
    drop(engine);
    super::tests_query::seed_copy_cleanup(&db);
}
