//! 同音绿词评测（G1，支持「可接受替代读法」口径）。
//!
//! 目标：同一拼音串的绿词候选里，正句是否压过同音替换负样本。
//! 用 `assets/eval/green_homophone.tsv`（single 单字口语 + mixed PFR 句），
//! 只测量不断言阈值；A/B 用 `X1_EVAL_DB` 指向无 POS 表的副本即可关掉语法层。
//!
//! **报数口径**：合理的歧义完全允许——只要符合语法、
//! 有意义，就不能算错。语料第 5 列 `alts` 记录已审出的合法替代读法：
//! - `正Top1/正Top3/正Any`：命中期望句（严格，保持历史可比）；
//! - `可接受Top1`：命中正句**或**任一替代读法（不算错）；
//! - `负Top1/负Top3/负Any`：不成立的读法抢到首位/前 3/候选内。
//! 标注规则：替换后整句仍合语法且语义连贯 → alts；含不成词/不成话序列 →
//! 保留 negatives。**不得为合法歧义加机制**。
//!
//! 运行：
//! `cargo test -p x1core --release --lib green_homophone_eval -- --nocapture`
//! 对齐线上口径（微型语法模型在场）须设
//! `X1_EVAL_GRAMMAR_MODEL=<仓库绝对路径>/x1core/assets/x1grammar.bin`（相对路径
//! 解析不到，复制失败直接 panic）；不设即历史口径，两种口径的数字不可互比。

use crate::engine::Engine;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::OnceLock;

const SEED_DB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/x1pinyin.db");
const CASES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/eval/green_homophone.tsv"
);

fn eval_db_path() -> String {
    std::env::var("X1_EVAL_DB").unwrap_or_else(|_| SEED_DB.to_string())
}

/// 只读副本（VACUUM INTO）；语义同 eval_baseline/eval_homophone。
fn isolated_db_path() -> String {
    static COPY: OnceLock<String> = OnceLock::new();
    COPY.get_or_init(|| {
        let src = eval_db_path();
        // 独立子目录（不是 test-tmp 顶层）：微型模型按「DB 同目录」发现，
        // 顶层伴随文件会被 seed_copy 的裸文件副本互见，污染其它并行测试。
        let dir = crate::test_tmp::dir().join(format!(
            "x1_green_homophone_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create eval dir");
        let dst = dir.join("eval.db");
        let dst_str = dst.to_string_lossy().into_owned();
        let copied =
            rusqlite::Connection::open_with_flags(&src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|c| c.execute("VACUUM INTO ?1", rusqlite::params![&dst_str]))
                .is_ok();
        if copied {
            // 微型语法模型按「DB 同目录」发现；评测副本默认在 test-tmp，需要显式带过去。
            // 复制失败直接 panic（与 eval_baseline 同款）：静默降级会产出不带模型
            // 的数字，被误当成线上口径比较。路径须为绝对路径（工作目录是 x1core/）。
            if let Ok(src_model) = std::env::var("X1_EVAL_GRAMMAR_MODEL") {
                let dst_model = dst.with_file_name("x1grammar.bin");
                std::fs::copy(&src_model, &dst_model).unwrap_or_else(|e| {
                    panic!(
                        "X1_EVAL_GRAMMAR_MODEL 复制失败（须用绝对路径）：{src_model} → {}：{e}",
                        dst_model.display()
                    )
                });
                eprintln!(
                    "[green_homophone] 微型语法模型副本 → {}",
                    dst_model.display()
                );
            }
            eprintln!("[green_homophone] 源 DB 只读副本 → {dst_str}");
            dst_str
        } else {
            eprintln!("[green_homophone] 警告：副本创建失败，直接使用源 DB {src}");
            src
        }
    })
    .clone()
}

struct Case {
    subset: String,
    input: String,
    positive: String,
    /// 不成立的读法（必须被正句压过）。
    negatives: Vec<String>,
    /// 可接受替代读法（口径：合理歧义不算错，见文件头）。
    alts: Vec<String>,
}

#[derive(Default)]
struct Stats {
    n: usize,
    pos1: usize,
    pos3: usize,
    pos_any: usize,
    /// 可接受 Top1/Top3/Any：正句或任一替代读法（合理歧义不算错）。
    acc1: usize,
    acc3: usize,
    acc_any: usize,
    neg1: usize,
    neg3: usize,
    neg_any: usize,
}

impl Stats {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        pos1: bool,
        pos3: bool,
        pos_any: bool,
        neg1: bool,
        neg3: bool,
        neg_any: bool,
        acc1: bool,
        acc3: bool,
        acc_any: bool,
    ) {
        self.n += 1;
        self.pos1 += pos1 as usize;
        self.pos3 += pos3 as usize;
        self.pos_any += pos_any as usize;
        self.acc1 += acc1 as usize;
        self.acc3 += acc3 as usize;
        self.acc_any += acc_any as usize;
        self.neg1 += neg1 as usize;
        self.neg3 += neg3 as usize;
        self.neg_any += neg_any as usize;
    }
}

/// 解析 G1 语料。
///
/// 列布局（6 列）：`subset / input / positive / negatives /
/// alts / source`。`alts` 以 `|` 分隔，`-` 或空 = 无；**旧 5 列布局
/// （subset/input/positive/negatives/source）仍可读**（alts 为空）——
/// 兼容历史分支/外部副本，避免格式升级把旧文件判为空集。
fn parse_cases(text: &str) -> Vec<Case> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let alts: Vec<String> = if cols.len() >= 6 {
            cols[4]
                .split('|')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && *s != "-")
                .map(|s| s.to_string())
                .collect()
        } else {
            Vec::new()
        };
        out.push(Case {
            subset: cols[0].to_string(),
            input: cols[1].to_string(),
            positive: cols[2].to_string(),
            negatives: cols[3]
                .split('|')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && *s != "-")
                .map(|s| s.to_string())
                .collect(),
            alts,
        });
    }
    out
}

fn load_cases() -> Vec<Case> {
    let mut text = String::new();
    for line in
        BufReader::new(std::fs::File::open(CASES).expect("open green_homophone.tsv")).lines()
    {
        text.push_str(&line.expect("read green_homophone.tsv"));
        text.push('\n');
    }
    parse_cases(&text)
}

#[test]
fn green_homophone_eval() {
    let cases = load_cases();
    assert!(!cases.is_empty(), "评测集为空");
    let mut engine = match Engine::new_with_db(&isolated_db_path()) {
        Ok(e) => e,
        Err(e) => panic!("打开评测 DB 失败: {e}"),
    };
    engine.set_smart_word_zh_enabled(false);
    if std::env::var("X1_EVAL_GRAMMAR_MICRO")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        engine.set_grammar_micro_enabled(true);
        assert!(
            engine.grammar_micro_info().is_some(),
            "X1_EVAL_GRAMMAR_MICRO=1 但模型未加载（检查 X1_EVAL_GRAMMAR_MODEL）"
        );
        eprintln!("[green_homophone] 微型语法模型：开");
    }

    let mut by_subset: HashMap<String, Stats> = HashMap::new();
    let mut total = Stats::default();
    let mut shown = 0usize;
    for case in &cases {
        // 每例独立：不让上一句的上下文影响下一句的变体/排序。
        engine.clear_context();
        let cands = engine.process(&case.input);
        let top: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_ref()).collect();
        let all: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
        let pos1 = top.first().copied() == Some(case.positive.as_str());
        let pos3 = top.iter().any(|t| *t == case.positive);
        let pos_any = all.iter().any(|t| *t == case.positive);
        // 可接受读法 = 正句或替代读法（口径：合理歧义不算错）。
        let accept = |t: &str| t == case.positive || case.alts.iter().any(|a| a == t);
        let acc1 = top.first().map(|t| accept(t)).unwrap_or(false);
        let acc3 = top.iter().any(|t| accept(t));
        let acc_any = all.iter().any(|t| accept(t));
        let neg1 = top
            .first()
            .map(|t| case.negatives.iter().any(|n| n == t))
            .unwrap_or(false);
        let neg3 = top.iter().any(|t| case.negatives.iter().any(|n| n == t));
        let neg_any = all.iter().any(|t| case.negatives.iter().any(|n| n == t));
        by_subset.entry(case.subset.clone()).or_default().add(
            pos1, pos3, pos_any, neg1, neg3, neg_any, acc1, acc3, acc_any,
        );
        total.add(
            pos1, pos3, pos_any, neg1, neg3, neg_any, acc1, acc3, acc_any,
        );
        if !acc1 && shown < 20 {
            shown += 1;
            eprintln!(
                "[miss] {} {} 正={} 首={:?} 负={:?} 替代={:?}",
                case.subset, case.input, case.positive, top, case.negatives, case.alts
            );
        }
    }

    eprintln!("── 同音绿词评测（G1）──");
    eprintln!("  口径：正Top1=命中期望句（严格，连续基线）；可接受Top1=正句或替代读法（合理歧义不算错）；负=不成立读法抢到首位");
    for (subset, s) in &by_subset {
        eprintln!(
            "{subset:8} n={:3} 正Top1={:3}/{:<3} 可接受Top1={:3}/{:<3} 正Top3={:3}/{:<3} 正Any={:3}/{:<3} 负Top1={:3} 负Top3={:3} 负Any={:3}",
            s.n, s.pos1, s.n, s.acc1, s.n, s.pos3, s.n, s.pos_any, s.n, s.neg1, s.neg3, s.neg_any
        );
    }
    eprintln!(
        "total    n={:3} 正Top1={:3}/{:<3} 可接受Top1={:3}/{:<3} 正Top3={:3}/{:<3} 正Any={:3}/{:<3} 负Top1={:3} 负Top3={:3} 负Any={:3}",
        total.n, total.pos1, total.n, total.acc1, total.n, total.pos3, total.n, total.pos_any, total.n, total.neg1, total.neg3, total.neg_any
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 6 列格式：alts 解析、`-` 视为空、空 negatives 容错。
    #[test]
    fn test_parse_cases_six_columns() {
        let text = "\
# 注释
single\tshuodedui\t说得对\t烁得对\t说的对\tcolloquial
single\tmeishuile\t没谁了\t-\t没水了\tcolloquial
mixed\teluosimaicongshuxuyuan\t俄罗斯买枞树许愿\t-\t厄洛斯买枞树许愿|俄罗斯卖枞树许愿\tpfr2014
";
        let cases = parse_cases(text);
        assert_eq!(cases.len(), 3);
        assert_eq!(cases[0].negatives, vec!["烁得对"]);
        assert_eq!(cases[0].alts, vec!["说的对"]);
        assert!(cases[1].negatives.is_empty(), "`-` 应解析为空负样本");
        assert_eq!(cases[1].alts, vec!["没水了"]);
        assert_eq!(cases[2].alts.len(), 2, "多个替代读法按 `|` 拆分");
    }

    /// 旧 5 列格式兼容：alts 为空，negatives/source 不串列。
    #[test]
    fn test_parse_cases_legacy_five_columns() {
        let text = "single\tkeyide\t可以的\t刻以的|可一的\tcolloquial\n";
        let cases = parse_cases(text);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].negatives, vec!["刻以的", "可一的"]);
        assert!(cases[0].alts.is_empty(), "旧格式不得凭空产生替代读法");
    }

    /// 语料纪律：替代读法不得同时出现在负样本里（语义自相矛盾），
    /// 且不得与正句相同（否则「可接受」恒真，指标失去意义）。
    #[test]
    fn test_corpus_alts_disjoint_from_negatives() {
        let cases = load_cases();
        let mut bad = Vec::new();
        for c in &cases {
            for a in &c.alts {
                if a == &c.positive {
                    bad.push(format!("{}：替代读法与正句相同「{}」", c.input, a));
                }
                if c.negatives.iter().any(|n| n == a) {
                    bad.push(format!("{}：替代读法同时是负样本「{}」", c.input, a));
                }
            }
        }
        assert!(bad.is_empty(), "G1 语料口径冲突：\n{}", bad.join("\n"));
    }
}
