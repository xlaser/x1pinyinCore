//! 整句正确率评测基线。
//!
//! 纯测量模块，不改任何引擎逻辑。基于固定语料 `assets/eval/sentences.tsv`，
//! 在冷启动引擎（种子 DB + 无用户历史）上跑整句解码，输出：
//! - Top1 命中率（首候选严格相等）
//! - Top3 命中率（期望句出现在前 3）
//! - 字级准确率（首候选与期望句的字符 LCS Dice 系数，部分正确的量化）
//! - 错误归因（rank_miss / dict_missing / partial / seg_fail）
//!
//! 运行：
//! ```bash
//! cargo test -p x1core --release eval_baseline -- --nocapture
//! # 真冷启动（纯净种子，无用户运行时数据）：
//! # 先准备 assets/eval/pristine_seed.db（不入 git）
//! X1_EVAL_DB=x1core/assets/eval/pristine_seed.db cargo test -p x1core --release --lib eval_baseline -- --nocapture
//! ```
//! 评测集三档：`X1_EVAL_SET=core|ext|full`（默认 `full`）。
//! `core` = 原 500 句（`sentences.tsv`，连续基线）；`ext` = 扩充集 6153 句
//! （`sentences_ext.tsv`，口语对话为主、带冷热标注，见 `eval_ext.rs`）。
//! 报告分层：按类目、按冷热桶（冷=相邻词对全未进种子 bigram，看纯算法能力）、
//! 按长度桶，并单列 core 子集（与历史数字直接可比）。
//! ext 与 core 分布不同，数字不可直接比；一切 A/B 须同集对照。
//! 微型语法模型口径：线上 dict.db 旁有 `x1grammar.bin`，引擎
//! 默认启用微型语法分；本评测的副本默认**不带**模型（历史口径）。报数 / 两臂
//! 对比要对齐线上口径时必须设
//! `X1_EVAL_GRAMMAR_MODEL=<仓库绝对路径>/x1core/assets/x1grammar.bin`
//! （相对路径解析不到，复制失败直接 panic）。两种口径的数字不可互比。
//! 人类可读摘要走 stderr，机器可读 JSON 固定写 `<系统临时目录>/x1_eval_baseline.json`。
//! JSON 记录 git commit + DB 路径 / DB / 语料 sha256，确保版本对比时
//! 知道语料与词库版本是否一致（改了 DB 或语料后旧基线不可直接比）。
//!
//! 教训：repo 种子会被构建流程合并开发者运行时数据
//! （user_words/user_counts/context_snapshot），直接测得到的是"冷启动 +
//! 开发者个人语言模型"的混合结果——真冷启动必须用纯净种子（X1_EVAL_DB）。
//! 且若种子 freq 被意外损坏，单测全绿
//! 也察觉不到，只有本评测的 Top1 大幅波动能暴露。
//!
//! 本测试不 assert 任何阈值——基线是测量工具不是守门员，
//! 任何排序/词库改动后都应能跑出报告（变好或变差都是有效信息）。
//!
//! **报数口径**：**合理的歧义完全允许**——只要符合
//! 语法、有意义，就不能算错。语料第 5 列 `alts` 记录已审出的可接受替代读法
//! （见 `eval_ext::Row::alts`）：本评测同时报告**严格 Top1**（命中语料原句，
//! 连续基线）与**可接受 Top1**（期望句或任一替代读法）。引用差异时必须把
//! 「真错」与「合法歧义」分开报，并且**不得为合法歧义加机制**（例：
//! 「这个公式问题」→「这个共识问题」两读法都成立，只是后者不如前者贴合语境；
//! G1 的负样本也已按同一口径标注，只保留不成立的读法）。

#[cfg(test)]
pub(crate) mod tests {
    use crate::engine::Engine;
    use std::collections::BTreeMap;
    use std::fmt::Write as _;

    /// 语料路径（相对 crate 根，不打包进二进制，测试期从文件系统读）。
    const CORPUS_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/eval/sentences.tsv");
    /// 种子 DB 路径（与 eval.rs cold_engine 一致）。
    const SEED_DB_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/x1pinyin.db");
    /// JSON 输出路径（跨平台：系统临时目录，便于跨版本对比脚本读取）。
    fn json_out() -> String {
        std::env::temp_dir()
            .join("x1_eval_baseline.json")
            .display()
            .to_string()
    }

    /// 一条评测用例。
    struct Case {
        category: String,
        input: String,
        expected: String,
        /// 可接受替代读法（口径见 `eval_ext::Row::alts`）：命中任一即「不算错」。
        alts: Vec<String>,
        /// 冷热桶（仅扩充集带标注；core 为 None）。
        heat: Option<crate::eval_ext::Heat>,
        /// 是否来自原 500 句（core，连续基线）。
        is_core: bool,
    }

    /// 单条用例的评测结果。
    struct CaseResult {
        category: String,
        input: String,
        expected: String,
        top1: String,
        hit1: bool,
        /// 可接受 Top1：命中期望句或任一替代读法（合理歧义不算错）。
        /// 严格 `hit1` 保持不变以维持历史基线可比性。
        ok1: bool,
        hit3: bool,
        char_acc: f64,
        /// 错误归因：hit / rank_miss / dict_missing / partial / seg_fail。
        cause: &'static str,
        heat: Option<crate::eval_ext::Heat>,
        is_core: bool,
    }

    /// 解析 TSV 语料（# 开头注释、空行跳过；列：category\tinput\texpected\tnote?）。
    fn load_corpus() -> Vec<Case> {
        let text = std::fs::read_to_string(CORPUS_PATH)
            .unwrap_or_else(|e| panic!("语料读取失败 {}: {}", CORPUS_PATH, e));
        crate::eval_ext::parse_tsv(&text)
            .into_iter()
            .map(|r| Case {
                category: r.category,
                input: r.input,
                expected: r.expected,
                alts: r.alts,
                heat: None,
                is_core: true,
            })
            .collect()
    }

    /// 扩充集（`sentences_ext.tsv`）：口语对话为主，每句带冷热标注。
    fn load_ext() -> Vec<Case> {
        let text = std::fs::read_to_string(crate::eval_ext::EXT_PATH)
            .unwrap_or_else(|e| panic!("扩充集读取失败 {}: {}", crate::eval_ext::EXT_PATH, e));
        crate::eval_ext::parse_tsv(&text)
            .into_iter()
            .map(|r| Case {
                heat: crate::eval_ext::Heat::parse(&r.note),
                category: r.category,
                input: r.input,
                expected: r.expected,
                alts: r.alts,
                is_core: false,
            })
            .collect()
    }

    /// 评测集选择：`X1_EVAL_SET=core|ext|full`（默认 `full`）。
    fn load_cases() -> (Vec<Case>, &'static str) {
        let set = std::env::var("X1_EVAL_SET").unwrap_or_default();
        let (cases, name) = match set.as_str() {
            "core" => (load_corpus(), "core"),
            "ext" => (load_ext(), "ext"),
            "" | "full" => {
                let mut c = load_corpus();
                c.extend(load_ext());
                (c, "full")
            }
            other => panic!("X1_EVAL_SET 取值非法 {other:?}（core | ext | full）"),
        };
        (cases, name)
    }

    /// 字符级 LCS 长度（句子短，O(n×m) DP 足够）。
    fn lcs_len(a: &[char], b: &[char]) -> usize {
        let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in 1..=a.len() {
            for j in 1..=b.len() {
                dp[i][j] = if a[i - 1] == b[j - 1] {
                    dp[i - 1][j - 1] + 1
                } else {
                    dp[i - 1][j].max(dp[i][j - 1])
                };
            }
        }
        dp[a.len()][b.len()]
    }

    /// 字级准确率：Dice 系数 2·LCS/(|a|+|b|)。对「大部分对、错一两个字」
    /// 的整句给出 0~1 的连续分，比 0/1 命中率更敏感地反映渐进改善。
    fn char_accuracy(expected: &str, actual: &str) -> f64 {
        let a: Vec<char> = expected.chars().collect();
        let b: Vec<char> = actual.chars().collect();
        if a.is_empty() && b.is_empty() {
            return 1.0;
        }
        let l = lcs_len(&a, &b) as f64;
        2.0 * l / (a.len() + b.len()) as f64
    }

    /// 期望句的「多字词覆盖率」：贪心最长匹配（窗口 ≤4）把期望句切成词库词条，
    /// 返回被多字词（len≥2）覆盖的字符比例。单字兜底不计入覆盖。
    ///
    /// 用于 dict_missing 归因：覆盖率低说明期望句的内容词词库根本没有
    /// （如「社恐」「内卷」），再好的切分排序也拼不出来（词库扩容的直接目标）。
    /// 反之覆盖率高但引擎没拼对，问题在切分/排序而非词库。
    ///
    /// 这比「相邻 2-gram 命中率」准确：2-gram 把「太棒了」的「然了」这类
    /// 跨词边界窗口也算作缺失，短句误报率极高。
    fn dict_word_coverage(engine: &Engine, expected: &str) -> f64 {
        let chars: Vec<char> = expected.chars().collect();
        if chars.is_empty() {
            return 1.0;
        }
        let mut covered = 0usize;
        let mut i = 0usize;
        while i < chars.len() {
            let mut matched = 0usize;
            let max_len = (chars.len() - i).min(4);
            for len in (2..=max_len).rev() {
                let word: String = chars[i..i + len].iter().collect();
                if engine.dict.contains_text(&word) {
                    matched = len;
                    break;
                }
            }
            if matched > 0 {
                covered += matched;
                i += matched;
            } else {
                i += 1; // 单字兜底，不计覆盖
            }
        }
        covered as f64 / chars.len() as f64
    }

    /// 错误归因（只对 Top1 miss 分类），优先级从上到下：
    /// 1. rank_miss：期望句在完整候选列表里但不在 Top3 → 排序问题
    /// 2. dict_missing：期望句多字词覆盖率 < 0.5 → 词库缺失
    /// 3. partial：字级准确率 ≥ 0.7 → 接近正确，切分/选词小错
    /// 4. seg_fail：其余 → 切分/整句组合失败
    fn classify(
        engine: &Engine,
        all_texts: &[String],
        expected: &str,
        char_acc: f64,
    ) -> &'static str {
        if all_texts.iter().any(|t| t == expected) {
            return "rank_miss";
        }
        if dict_word_coverage(engine, expected) < 0.5 {
            return "dict_missing";
        }
        if char_acc >= 0.7 {
            return "partial";
        }
        "seg_fail"
    }

    /// 冷启动引擎（与 eval.rs cold_engine 相同语义：种子 DB + 无用户历史）。
    ///
    /// DB 路径可用环境变量 `X1_EVAL_DB` 覆盖（评测变体扫描用：
    /// 指向 assets/eval/pristine_seed.db 测真冷启动，或指向变体 DB）。
    /// 默认仍用 repo 种子，行为与之前一致。
    fn eval_db_path() -> String {
        std::env::var("X1_EVAL_DB").unwrap_or_else(|_| SEED_DB_PATH.to_string())
    }

    /// **评测专用 DB 副本路径**：评测全程只读副本，绝不碰源 DB。
    ///
    /// 为什么必须复制（真实事故 + 可复现性）：
    /// - `Engine::new_with_db` 打开 DB 即做 journal→WAL 转换并写 db_meta，
    ///   传入的**源文件被就地修改**——用 `X1_EVAL_DB=assets/eval/pristine_seed.db`
    ///   跑一次评测，pristine 种子就长大 8KB，同一 commit 跑两次结果不同。
    /// - 评测语义是"冷启动"：任何写回都在给下一次评测偷偷预热，
    ///   `seed_db_sha256` 记录也会随运行漂移，无法定位差异来源。
    ///
    /// 实现：`VACUUM INTO`（SQLite 原生整库快照，自带一致性，无需处理 -wal/-shm
    /// 边车）复制到临时目录，进程内只做一次（`OnceLock`）。失败时退回原路径并
    /// 打印警告——评测仍可跑，只是失去隔离保证。
    fn isolated_db_path() -> String {
        use std::sync::OnceLock;
        static COPY: OnceLock<String> = OnceLock::new();
        COPY.get_or_init(|| {
            let src = eval_db_path();
            // DB 副本（53MB 级）落项目 target/test-tmp（测试产物绝不进系统临时目录）。
            // JSON 结果文件仍走 temp_dir——固定契约路径，见 test_tmp 模块文档。
            // 独立子目录（与 green_homophone 同款）：微型语法模型按
            // 「DB 同目录」发现，副本若落 test-tmp 顶层，A/B 暂存的 x1grammar.bin
            // 会被其它并行测试的顶层裸副本互见（污染对照组臂）。
            let dir = crate::test_tmp::dir().join(format!(
                "x1_eval_baseline_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir).expect("create eval dir");
            let dst = dir.join("eval.db");
            let dst_str = dst.to_string_lossy().into_owned();
            let copied = rusqlite::Connection::open_with_flags(
                &src,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .and_then(|c| c.execute("VACUUM INTO ?1", rusqlite::params![&dst_str]))
            .is_ok();
            if copied {
                // 微型语法模型按「DB 同目录」发现：
                // 评测副本默认不带模型 = 引擎降级回退 legacy——需要带模型对比时
                // 必须显式带过去（X1_EVAL_GRAMMAR_MODEL 指向 x1grammar.bin），
                // 与 green_homophone 的暂存同款；不设 env 的普通跑保持历史口径。
                //
                // 复制失败直接 panic：否则会静默继续，拿到的是不带
                // 模型的降级数字，却会被拿去和带模型的基线相比（实测可差
                // 97 句输出）。路径必须是绝对路径——测试进程工作目录是 x1core/，
                // 仓库相对路径在这里解析不到。
                if let Ok(src_model) = std::env::var("X1_EVAL_GRAMMAR_MODEL") {
                    let dst_model = dir.join("x1grammar.bin");
                    std::fs::copy(&src_model, &dst_model).unwrap_or_else(|e| {
                        panic!(
                            "X1_EVAL_GRAMMAR_MODEL 复制失败（须用绝对路径）：{src_model} → {}：{e}",
                            dst_model.display()
                        )
                    });
                    eprintln!("[eval_baseline] 微型语法模型副本 → {}", dst_model.display());
                }
                eprintln!("[eval_baseline] 源 DB 只读副本 → {}", dst_str);
                dst_str
            } else {
                eprintln!(
                    "[eval_baseline] 警告：DB 副本创建失败，直接使用源 DB {src}（源文件可能被改写）"
                );
                src
            }
        })
        .clone()
    }

    fn cold_engine() -> Engine {
        let mut engine = match Engine::new_with_db(&isolated_db_path()) {
            Ok(e) => e,
            Err(_) => {
                eprintln!("[eval_baseline] 警告：种子 DB 不可用，回退内置词库");
                Engine::new()
            }
        };
        // 智能单词识别关闭：英文候选会挤占 Top1 位次，
        // 评测保持「纯中文候选」口径——Top1 64.8% 基线连续可比。
        engine.set_smart_word_zh_enabled(false);
        engine
    }

    /// 文件 sha256（纯 Rust 实现，跨平台一致；读取失败返回 "unknown"，不影响评测本身）。
    ///
    /// 原实现 shell out 系统 `shasum`：Windows 没有该可执行文件（Git Bash 里的
    /// 是 perl 脚本，`Command` 无法 spawn），静默失败后本字段恒为 "unknown"，
    /// 「跨轮对比前先确认词库/语料版本一致」的溯源在 Windows 开发机上从未生效。
    fn sha256_of(path: &str) -> String {
        crate::sha256::sha256_of_file(path).unwrap_or_else(|| "unknown".to_string())
    }

    /// 当前 git 短 commit（失败返回 "unknown"）。
    fn git_commit() -> String {
        std::process::Command::new("git")
            .args(["rev-parse", "--short", "HEAD"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    }

    /// JSON 字符串转义（UTF-8 原样输出，只转义引号/反斜杠/控制字符）。
    fn json_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out
    }

    /// 分类统计聚合。
    #[derive(Default)]
    struct CatStat {
        total: usize,
        hit1: usize,
        /// 可接受 Top1（期望句或替代读法）——合理歧义不算错。
        ok1: usize,
        hit3: usize,
        acc_sum: f64,
    }

    /// 整句正确率基线评测主入口。
    ///
    /// 跑全部语料，输出 stderr 摘要 + 系统临时目录下的 x1_eval_baseline.json。
    /// 不 assert 阈值（见模块头注释），只保证「报告生成成功」。
    #[test]
    fn eval_baseline() {
        let (cases, eval_set) = load_cases();
        let engine = cold_engine();
        let started = std::time::Instant::now();

        let mut results: Vec<CaseResult> = Vec::with_capacity(cases.len());
        for case in &cases {
            let cands = engine.process(&case.input);
            let all_texts: Vec<String> = cands.iter().map(|c| c.text.as_ref().to_owned()).collect();
            let top1 = all_texts.first().cloned().unwrap_or_default();
            let hit1 = top1 == case.expected;
            let ok1 = hit1 || case.alts.contains(&top1);
            let hit3 = all_texts.iter().take(3).any(|t| *t == case.expected);
            let acc = char_accuracy(&case.expected, &top1);
            let cause = if hit1 {
                "hit"
            } else {
                classify(&engine, &all_texts, &case.expected, acc)
            };
            results.push(CaseResult {
                category: case.category.clone(),
                input: case.input.clone(),
                expected: case.expected.clone(),
                top1,
                hit1,
                ok1,
                hit3,
                char_acc: acc,
                cause,
                heat: case.heat,
                is_core: case.is_core,
            });
        }

        // ---- 聚合 ----
        let total = results.len();
        let hit1 = results.iter().filter(|r| r.hit1).count();
        let ok1 = results.iter().filter(|r| r.ok1).count();
        let hit3 = results.iter().filter(|r| r.hit3).count();
        let acc_avg = results.iter().map(|r| r.char_acc).sum::<f64>() / total.max(1) as f64;

        let mut by_cat: BTreeMap<String, CatStat> = BTreeMap::new();
        let mut by_cause: BTreeMap<&str, usize> = BTreeMap::new();
        // 冷热桶 / 长度桶 / core 子集（core 无冷热标注）。
        let mut by_heat: BTreeMap<&'static str, CatStat> = BTreeMap::new();
        let mut by_len: BTreeMap<&'static str, CatStat> = BTreeMap::new();
        let mut core_stat = CatStat::default();
        for r in &results {
            let add = |s: &mut CatStat| {
                s.total += 1;
                s.hit1 += r.hit1 as usize;
                s.ok1 += r.ok1 as usize;
                s.hit3 += r.hit3 as usize;
                s.acc_sum += r.char_acc;
            };
            add(by_cat.entry(r.category.clone()).or_default());
            if let Some(h) = r.heat {
                add(by_heat.entry(h.label()).or_default());
            }
            add(by_len
                .entry(crate::eval_ext::length_bucket(&r.expected))
                .or_default());
            if r.is_core {
                add(&mut core_stat);
            }
            if !r.hit1 {
                *by_cause.entry(r.cause).or_insert(0) += 1;
            }
        }

        // ---- stderr 人类可读摘要 ----
        eprintln!("\n========== 整句正确率基线 ==========");
        eprintln!(
            "Top1: {}/{} ({:.1}%)   可接受Top1（含合法歧义替代）: {}/{} ({:.1}%)   Top3: {}/{} ({:.1}%)   字级准确率均值: {:.1}%",
            hit1,
            total,
            hit1 as f64 * 100.0 / total as f64,
            ok1,
            total,
            ok1 as f64 * 100.0 / total as f64,
            hit3,
            total,
            hit3 as f64 * 100.0 / total as f64,
            acc_avg * 100.0
        );
        eprintln!(
            "  口径：严格 Top1 只衡量是否命中语料原句；可接受 Top1 = 期望句或语料标注的替代读法（合理歧义不算错）"
        );
        eprintln!("---------- 分类明细 ----------");
        for (cat, s) in &by_cat {
            eprintln!(
                "  {:<6} Top1 {:>3}/{:<3} ({:>5.1}%)  Top3 {:>3}/{:<3} ({:>5.1}%)  字准 {:.1}%",
                cat,
                s.hit1,
                s.total,
                s.hit1 as f64 * 100.0 / s.total as f64,
                s.hit3,
                s.total,
                s.hit3 as f64 * 100.0 / s.total as f64,
                s.acc_sum * 100.0 / s.total as f64
            );
        }
        let rate = |hit: usize, n: usize| hit as f64 * 100.0 / n.max(1) as f64;
        let print_stat = |title: &str, m: &BTreeMap<&str, CatStat>| {
            eprintln!("---------- {title} ----------");
            for (k, st) in m {
                eprintln!(
                    "  {:<9} Top1 {:>4}/{:<4} ({:>5.1}%)  可接受 {:>4}  Top3 {:>4}  字准 {:.1}%",
                    k,
                    st.hit1,
                    st.total,
                    rate(st.hit1, st.total),
                    st.ok1,
                    st.hit3,
                    st.acc_sum * 100.0 / st.total.max(1) as f64
                );
            }
        };
        print_stat("冷热桶（扩充集：冷=相邻词对全未进种子 bigram）", &by_heat);
        print_stat("长度桶（按期望句字数）", &by_len);
        if eval_set == "full" {
            eprintln!("---------- core 子集（原 500 句，连续基线）----------");
            eprintln!(
                "  Top1: {}/{} ({:.1}%)   可接受Top1: {}/{} ({:.1}%)   Top3: {}/{} ({:.1}%)   字准 {:.1}%",
                core_stat.hit1,
                core_stat.total,
                rate(core_stat.hit1, core_stat.total),
                core_stat.ok1,
                core_stat.total,
                rate(core_stat.ok1, core_stat.total),
                core_stat.hit3,
                core_stat.total,
                rate(core_stat.hit3, core_stat.total),
                core_stat.acc_sum * 100.0 / core_stat.total.max(1) as f64
            );
        }
        eprintln!(
            "---------- 错误归因（Top1 miss {} 条） ----------",
            total - hit1
        );
        for (cause, n) in &by_cause {
            eprintln!("  {:<12} {}", cause, n);
        }
        eprintln!("---------- Miss 明细（最多 30 条） ----------");
        for (shown, r) in results.iter().filter(|r| !r.hit1).enumerate() {
            if shown >= 30 {
                eprintln!("  ... 其余见 JSON");
                break;
            }
            eprintln!(
                "  [{}][{}] {} → 期望「{}」实际「{}」字准{:.0}%",
                r.category,
                r.cause,
                r.input,
                r.expected,
                r.top1,
                r.char_acc * 100.0
            );
        }
        eprintln!("耗时: {:?}", started.elapsed());

        // ---- JSON 落盘 ----
        // 头部字段同样过 json_escape：db_path 在 Windows 上是 `F:\Projects\...`，
        // 裸写进去反斜杠不是合法 JSON 转义（`\P`），整个报告在 Windows 上
        // 无法被任何标准 JSON 解析器读取——评测的机器可读契约在 Windows 上
        // 是坏的（Linux/macOS 路径用 `/` 所以一直没暴露）。
        let mut json = String::with_capacity(64 * 1024);
        let _ = writeln!(
            json,
            "{{\n  \"version\": 2,\n  \"git_commit\": \"{}\",\n  \"db_path\": \"{}\",\n  \"seed_db_sha256\": \"{}\",\n  \"corpus_sha256\": \"{}\",\n  \"elapsed_ms\": {},",
            json_escape(&git_commit()),
            json_escape(&eval_db_path()),
            json_escape(&sha256_of(&eval_db_path())),
            json_escape(&sha256_of(CORPUS_PATH)),
            started.elapsed().as_millis()
        );
        let _ = writeln!(
            json,
            "  \"total\": {},\n  \"eval_set\": \"{}\",\n  \"top1\": {{\"hits\": {}, \"rate\": {:.4}}},\n  \"acceptable_top1\": {{\"hits\": {}, \"rate\": {:.4}}},\n  \"top3\": {{\"hits\": {}, \"rate\": {:.4}}},\n  \"char_accuracy_avg\": {:.4},",
            total,
            json_escape(eval_set),
            hit1,
            hit1 as f64 / total as f64,
            ok1,
            ok1 as f64 / total as f64,
            hit3,
            hit3 as f64 / total as f64,
            acc_avg
        );
        json.push_str("  \"by_category\": {");
        for (i, (cat, s)) in by_cat.iter().enumerate() {
            let _ = write!(
                json,
                "{}\"{}\": {{\"total\": {}, \"top1\": {}, \"ok1\": {}, \"top3\": {}, \"top1_rate\": {:.4}, \"ok1_rate\": {:.4}, \"top3_rate\": {:.4}, \"char_acc\": {:.4}}}",
                if i == 0 { "" } else { ", " },
                json_escape(cat),
                s.total,
                s.hit1,
                s.ok1,
                s.hit3,
                s.hit1 as f64 / s.total as f64,
                s.ok1 as f64 / s.total as f64,
                s.hit3 as f64 / s.total as f64,
                s.acc_sum / s.total as f64
            );
        }
        json.push_str("},\n  \"attribution\": {");
        for (i, (cause, n)) in by_cause.iter().enumerate() {
            let _ = write!(
                json,
                "{}\"{}\": {}",
                if i == 0 { "" } else { ", " },
                cause,
                n
            );
        }
        // 关闭 attribution 对象，再接分层对象（只增字段，既有键不变）。
        json.push('}');
        let write_stat = |json: &mut String, key: &str, m: &BTreeMap<&str, CatStat>| {
            json.push_str(&format!(",\n  \"{key}\": {{"));
            for (i, (k, st)) in m.iter().enumerate() {
                let _ = write!(
                    json,
                    "{}\"{}\": {{\"total\": {}, \"top1\": {}, \"ok1\": {}, \"top3\": {}, \"top1_rate\": {:.4}, \"ok1_rate\": {:.4}, \"top3_rate\": {:.4}, \"char_acc\": {:.4}}}",
                    if i == 0 { "" } else { ", " },
                    json_escape(k),
                    st.total,
                    st.hit1,
                    st.ok1,
                    st.hit3,
                    st.hit1 as f64 / st.total.max(1) as f64,
                    st.ok1 as f64 / st.total.max(1) as f64,
                    st.hit3 as f64 / st.total.max(1) as f64,
                    st.acc_sum / st.total.max(1) as f64
                );
            }
            json.push('}');
        };
        write_stat(&mut json, "by_heat", &by_heat);
        write_stat(&mut json, "by_length", &by_len);
        let _ = write!(
            json,
                ",\n  \"core_subset\": {{\"total\": {}, \"top1\": {}, \"ok1\": {}, \"top3\": {}, \"top1_rate\": {:.4}, \"ok1_rate\": {:.4}, \"top3_rate\": {:.4}, \"char_acc\": {:.4}}}",
            core_stat.total,
            core_stat.hit1,
            core_stat.ok1,
            core_stat.hit3,
            core_stat.hit1 as f64 / core_stat.total.max(1) as f64,
            core_stat.ok1 as f64 / core_stat.total.max(1) as f64,
            core_stat.hit3 as f64 / core_stat.total.max(1) as f64,
            core_stat.acc_sum / core_stat.total.max(1) as f64
        );
        json.push_str(",\n  \"cases\": [\n");
        for (i, r) in results.iter().enumerate() {
            let _ = writeln!(
                json,
                "    {{\"category\": \"{}\", \"input\": \"{}\", \"expected\": \"{}\", \"top1\": \"{}\", \"hit1\": {}, \"ok1\": {}, \"hit3\": {}, \"char_acc\": {:.4}, \"cause\": \"{}\", \"heat\": {}}}{}",
                json_escape(&r.category),
                json_escape(&r.input),
                json_escape(&r.expected),
                json_escape(&r.top1),
                r.hit1,
                r.ok1,
                r.hit3,
                r.char_acc,
                r.cause,
                r.heat
                    .map(|h| format!("\"{}\"", h.label()))
                    .unwrap_or_else(|| "null".into()),
                if i + 1 == results.len() { "" } else { "," }
            );
        }
        json.push_str("  ]\n}\n");

        std::fs::write(json_out(), &json)
            .unwrap_or_else(|e| panic!("JSON 写入失败 {}: {}", json_out(), e));
        eprintln!("JSON 已写入 {}", json_out());
    }

    /// 语料纪律守护。
    ///
    /// ① 预期句不得是词库真词：扩词库后原句"白送"（词库直出而非整句拼接），
    ///    评测数字虚高且不稳定；② 语料条目（input+expected）不得重复。
    ///
    /// 同时查种子的 `user_words`：评测引擎把这张表当用户词加载，句子在里面
    /// 同样是直出（实测「干不干」从 x1dict_words 移除后仍命中，靠的就是它）。合并门槛
    /// 降到 1 次后用户日常就会打到评测句，构建合并时同口径剔除，
    /// 本测试是回归守护。
    #[test]
    fn test_corpus_sentences_not_in_dict() {
        // 同时守护扩充集（sentences_ext.tsv）。
        let mut cases = load_corpus();
        cases.extend(load_ext());
        let conn = rusqlite::Connection::open_with_flags(
            SEED_DB_PATH,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap_or_else(|e| panic!("打开种子 DB 失败 {}: {}", SEED_DB_PATH, e));
        let mut offenders = Vec::new();
        for c in &cases {
            // 只查**预期句**：严格 Top1 若被词库整句直出，就是白送。
            // 替代读法（alts）不再查——「片段、不同义但语法
            // 成立的读法都算可接受」，这些 alt 本身是词库词（值得/对不起/冷）
            // 不影响它作为合法读法的资格；可接受口径衡量的是「读法是否成立」，
            // 不是「是否由组句器拼出」。
            for cand in std::iter::once(&c.expected) {
                let in_dict: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM x1dict_words WHERE simplified = ?1",
                        rusqlite::params![cand],
                        |row| row.get(0),
                    )
                    .unwrap_or(0);
                let in_user_words: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM user_words WHERE text = ?1",
                        rusqlite::params![cand],
                        |row| row.get(0),
                    )
                    .unwrap_or(0);
                if in_dict > 0 || in_user_words > 0 {
                    let where_ = if in_dict > 0 {
                        "x1dict_words"
                    } else {
                        "user_words"
                    };
                    offenders.push(format!("「{}」({}) 在 {}", cand, c.input, where_));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "以下 {} 条语料预期句在种子里（句子进库会让评测虚高；请从种子词库中剔除）:\n{}",
            offenders.len(),
            offenders.join("\n")
        );
    }

    /// 语料条目不得重复（input+expected 唯一）。
    #[test]
    fn test_corpus_no_duplicates() {
        // 同时守护扩充集（sentences_ext.tsv）。
        let mut cases = load_corpus();
        cases.extend(load_ext());
        let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
        let mut dups = Vec::new();
        for c in &cases {
            if !seen.insert((c.input.as_str(), c.expected.as_str())) {
                dups.push(format!("「{}」({})", c.expected, c.input));
            }
        }
        assert!(dups.is_empty(), "以下语料条目重复:\n{}", dups.join("\n"));
    }

    /// 语料自洽性守护。
    ///
    /// **不变量**：每条语料的 input 必须能由 expected 按词库切分拼出——
    /// 即存在一种切分，把 expected 切成若干词库词条（含单字），各词条拼音
    /// 连写恰好等于 input。违反此不变量的条目**任何算法都无法答对**（要么
    /// 输入漏了音节，要么期望句多字/错字），计入 Top1 分母只会压低评测数字、
    /// 掩盖真实改进——属于评测可信度守护。
    ///
    /// 曾查出并修正 21 条（4.2%）：input 侧漏字母/漏音节
    /// （nixianmangma→你现在忙吗 少 zai）、期望句多字（你现在在哪里 多一个「在」）、
    /// 音近错打（benben→版本 应为 banben）等，全部按 input 侧修正（期望句是标注真值）。
    ///
    /// 该检查是**冷启动视角**（只查种子词库，不含用户词）——语料本身按
    /// 冷启动设计（原则 2），用户词只在个人评测回放里出现。
    #[test]
    fn test_corpus_input_derivable_from_expected() {
        // 同时守护扩充集（sentences_ext.tsv）。
        let mut cases = load_corpus();
        cases.extend(load_ext());
        let conn = rusqlite::Connection::open_with_flags(
            SEED_DB_PATH,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap_or_else(|e| panic!("打开种子 DB 失败 {}: {}", SEED_DB_PATH, e));
        // 词条（≤4 字，整句切分用词上限）→ 全部读音（去空格），供 DP 逐段匹配。
        let mut stmt = conn
            .prepare("SELECT simplified, pinyin FROM x1dict_words")
            .unwrap();
        let mut entries: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        for row in rows {
            let (text, pinyin) = row.unwrap();
            if text.chars().count() <= 4 {
                entries
                    .entry(text)
                    .or_default()
                    .push(pinyin.chars().filter(|c| *c != ' ').collect());
            }
        }

        let mut offenders = Vec::new();
        for c in &cases {
            let chars: Vec<char> = c.expected.chars().collect();
            // DP：句子位置 + 输入位置 的可达集合；每步吃掉 1..=4 个汉字的一个词条。
            let mut reach: std::collections::HashSet<(usize, usize)> =
                std::collections::HashSet::new();
            reach.insert((0, 0));
            for i in 0..chars.len() {
                let states: Vec<usize> = reach
                    .iter()
                    .filter(|(ci, _)| *ci == i)
                    .map(|(_, j)| *j)
                    .collect();
                for j in states {
                    for len in 1..=4usize.min(chars.len() - i) {
                        let tile: String = chars[i..i + len].iter().collect();
                        if let Some(readings) = entries.get(&tile) {
                            for py in readings {
                                if c.input[j..].starts_with(py.as_str()) {
                                    reach.insert((i + len, j + py.len()));
                                }
                            }
                        }
                    }
                }
            }
            if !reach.contains(&(chars.len(), c.input.len())) {
                offenders.push(format!("「{}」({})", c.expected, c.input));
            }
        }
        assert!(
            offenders.is_empty(),
            "以下 {} 条语料的输入无法由期望句拼出（任何算法都答不对，请修正 input 侧）:\n{}",
            offenders.len(),
            offenders.join("\n")
        );
    }
}
