//! Engine 测试 · 口语动词-宾语搭配 DP 先验。
//!
//! 机制：`lm_prior_score` P2 miss 链新增第三级回退——种子 bigram miss →
//! collocation_freq miss → **x1colloc 口语搭配命中 → 伪计数小剂量加分**
//! （与 collocation 同公式 clamp(round(log2(c)/2),1,8)/64）。只给有口语
//! 搭配实据的 miss 补词汇证据（稀疏、定向），区别于已证失败的 POS 无差别
//! 语法先验。默认开（`X1_ORAL_VO=0` 逃生口）。
//!
//! 守护四点：
//! 1. 伪计数映射小剂量（纯函数）；
//! 2. 默认开（验证通过后的生产态）；
//! 3. 双 miss 锚点（信→你）开启后精确拿到公式分，关闭恒等基线；
//! 4. 既有链已覆盖的对（种子 bigram 命中 / collocation 命中）与无证据对
//!    开关零差异——机制只动双 miss 面，不撬既有平衡。
//!
//! 副本一律走 seed_copy（绝不直接开仓库种子）。

use super::*;
use crate::lm::{
    interpolated_logp, map_lm_score, oral_vo_pseudo_count, COLLOCATION_TOTAL_FLOOR, TOTAL_FREQ,
};

/// 向副本注入锚点证据（幂等；防种子漂移导致前置条件失效）。
fn inject_colloc(db: &str, prev: &str, curr: &str, count: u32) {
    let conn = rusqlite::Connection::open(db).expect("open seed copy");
    conn.execute(
        "INSERT OR REPLACE INTO x1colloc(prev,curr,count) VALUES (?1,?2,?3)",
        rusqlite::params![prev, curr, count],
    )
    .expect("inject colloc");
}

#[test]
fn test_oral_vo_pseudo_count_small_dose() {
    // 与 collocation_freq 伪 count 同公式：clamp(round(log2(c)/2), 1, 8)。
    // 口语计数 2..115 → 伪 1..3，真小剂量（collocation 词频伪 count 可达 8）。
    assert_eq!(oral_vo_pseudo_count(0), 1, "防御下限（调用方保证 >0）");
    assert_eq!(oral_vo_pseudo_count(2), 1);
    assert_eq!(oral_vo_pseudo_count(17), 2);
    assert_eq!(oral_vo_pseudo_count(45), 3);
    assert_eq!(oral_vo_pseudo_count(115), 3);
    assert_eq!(oral_vo_pseudo_count(1000), 5);
    assert_eq!(oral_vo_pseudo_count(1_000_000), 8, "上界钳制");
}

#[test]
fn test_oral_vo_default_on() {
    let db = super::tests_query::seed_copy("oral_vo_default");
    let engine = Engine::new_with_db(&db).expect("seed db");
    assert!(
        engine.oral_vo_enabled(),
        "默认开（验证通过后翻默认；X1_ORAL_VO=0 逃生口）"
    );
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_oral_vo_hook_fires_on_double_miss() {
    let db = super::tests_query::seed_copy("oral_vo_hit");
    // grammar 在 new_with_db 时加载 x1colloc——注入必须先于引擎构造。
    inject_colloc(&db, "信", "你", 17);
    let engine = Engine::new_with_db(&db).expect("seed db");

    // 前置：双 miss（种子 bigram + collocation 均无）且无用户证据。
    assert_eq!(
        engine.freq.seed_bigram_count_and_total("信", "你").0,
        0,
        "前置：种子 bigram 必须 miss（否则走不到新回退）"
    );
    assert!(
        engine.dict.collocation_freq("信", "你", "").is_none(),
        "前置：信你 不是词库组合词（否则 collocation 已覆盖）"
    );
    assert_eq!(engine.freq.user_word_bigram_count("信", "你"), 0);

    let freq = engine.dict.freq_for_text("你").expect("你 在词库");
    let ctx = vec!["信".to_string()];
    // 显式置两态（生产默认已开，不能假设初始态）。
    engine.set_oral_vo_enabled(false);
    let s_off = engine.lm_prior_score(&ctx, "你", freq);
    engine.set_oral_vo_enabled(true);
    let s_on = engine.lm_prior_score(&ctx, "你", freq);
    assert!(
        s_on > s_off,
        "双 miss 锚点应获小剂量加分：off={s_off} on={s_on}"
    );
    // 精确剂量：pseudo(17)=2，p2=2/64；ctx 只有一词 → p3=0。
    let p1 = (freq as f64 + 1.0) / (TOTAL_FREQ + 1.0);
    let expected = map_lm_score(interpolated_logp(
        p1,
        oral_vo_pseudo_count(17) as f64 / COLLOCATION_TOTAL_FLOOR as f64,
        0.0,
    ));
    assert_eq!(s_on, expected, "加分必须精确等于伪计数公式分");

    // 无证据对：开关零差异（机制不给无实据的 miss 补分）。
    assert_eq!(engine.freq.seed_bigram_count_and_total("信", "桌").0, 0);
    assert!(engine.dict.collocation_freq("信", "桌", "").is_none());
    assert_eq!(engine.grammar.colloc_count("信", "桌"), 0);
    let freq_zhuo = engine.dict.freq_for_text("桌").expect("桌 在词库");
    let s_miss_off = {
        engine.set_oral_vo_enabled(false);
        engine.lm_prior_score(&ctx, "桌", freq_zhuo)
    };
    engine.set_oral_vo_enabled(true);
    let s_miss_on = engine.lm_prior_score(&ctx, "桌", freq_zhuo);
    assert_eq!(s_miss_off, s_miss_on, "无搭配实据的 miss 不得补分");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_oral_vo_hook_inert_when_existing_chain_covers() {
    let db = super::tests_query::seed_copy("oral_vo_inert");
    inject_colloc(&db, "祝", "你们", 19);
    inject_colloc(&db, "吃", "啥", 45);
    let engine = Engine::new_with_db(&db).expect("seed db");

    // 祝→你们：种子 bigram 命中（PFR 有祝你们）→ 新回退不得介入。
    let (raw, _) = engine.freq.seed_bigram_count_and_total("祝", "你们");
    assert!(raw > 0, "前置：祝→你们 种子 bigram 应命中");
    let freq = engine.dict.freq_for_text("你们").expect("你们 在词库");
    let ctx = vec!["祝".to_string()];
    let a = engine.lm_prior_score(&ctx, "你们", freq);
    engine.set_oral_vo_enabled(true);
    let b = engine.lm_prior_score(&ctx, "你们", freq);
    assert_eq!(a, b, "种子 bigram 已覆盖的对开关零差异");

    // 吃→啥：collocation_freq 命中（吃啥 是词库词）→ 新回退不得介入。
    assert!(engine.dict.collocation_freq("吃", "啥", "").is_some());
    let freq_sha = engine.dict.freq_for_text("啥").expect("啥 在词库");
    let ctx2 = vec!["吃".to_string()];
    engine.set_oral_vo_enabled(false);
    let c = engine.lm_prior_score(&ctx2, "啥", freq_sha);
    engine.set_oral_vo_enabled(true);
    let d = engine.lm_prior_score(&ctx2, "啥", freq_sha);
    assert_eq!(c, d, "collocation 已覆盖的对开关零差异");
    super::tests_query::seed_copy_cleanup(&db);
}
