//! G1 同音绿词 miss 诊断：把 120 个 miss 分为
//! 生成缺口（正确句未被 DP 产出，pos_any=false）与排序缺口（产出了但非 Top1），
//! 并打印生成缺口明细供形态聚类。只读副本，不写库。
//!
//! 用法：cargo run -p x1core --release --example g1_diag
use std::io::{BufRead, BufReader};
use x1core::engine::Engine;

fn main() {
    let seed = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/x1pinyin.db");
    let dir = std::path::Path::new("target/test-tmp/g1_diag");
    let _ = std::fs::create_dir_all(dir);
    let db = dir.join("x1pinyin.db");
    std::fs::copy(seed, &db).expect("copy seed");
    let mut engine = Engine::new_with_db(db.to_str().unwrap()).expect("open");
    engine.set_smart_word_zh_enabled(false);

    let cases_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/eval/green_homophone.tsv"
    );
    let f = std::fs::File::open(cases_path).expect("open tsv");
    let mut gen_gap = Vec::new();
    let mut rank_gap = Vec::new();
    let mut hit = 0usize;
    let mut total = 0usize;
    let mut by_subset_gen = std::collections::HashMap::new();
    for line in BufReader::new(f).lines() {
        let line = line.unwrap();
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let subset = cols[0].to_string();
        let input = cols[1].to_string();
        let positive = cols[2].to_string();
        total += 1;
        engine.clear_context();
        let cands = engine.process(&input);
        let all: Vec<String> = cands.iter().map(|c| c.text.to_string()).collect();
        let top3 = all.iter().take(3).cloned().collect::<Vec<_>>().join("/");
        let pos1 = all.first().map(|s| s.as_str()) == Some(positive.as_str());
        let pos_any = all.contains(&positive);
        let negatives: Vec<&str> = cols[3].split('|').collect();
        let neg1 = all
            .first()
            .map(|t| negatives.contains(&t.as_str()))
            .unwrap_or(false);
        if neg1 {
            println!(
                "[NEG1] {input} 正={positive} top1={} top3={top3}",
                all.first().map(|s| s.as_str()).unwrap_or("")
            );
        }
        if pos1 {
            hit += 1;
        } else if pos_any {
            let rank = all.iter().position(|t| *t == positive).unwrap();
            rank_gap.push((subset, input, positive, rank, top3));
        } else {
            *by_subset_gen.entry(subset.clone()).or_insert(0usize) += 1;
            gen_gap.push((subset, input, positive, top3));
        }
    }
    println!("=== G1 诊断 total={total} hit={hit} ===");
    println!("生成缺口（pos_any=false）: {}", gen_gap.len());
    println!("排序缺口（pos_any=true, pos1=false）: {}", rank_gap.len());
    println!("生成缺口按 subset: {:?}", by_subset_gen);
    println!("\n=== 排序缺口明细（subset input positive rank top3）===");
    for (s, i, p, r, t) in &rank_gap {
        println!("[{s}] {i} 正={p} rank={r} top3={t}");
    }
    println!("\n=== 生成缺口明细（subset input positive top3）===");
    for (s, i, p, t) in &gen_gap {
        println!("[{s}] {i} 正={p} top3={t}");
    }
}
