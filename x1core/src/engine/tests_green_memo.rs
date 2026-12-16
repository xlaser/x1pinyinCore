//! Engine 测试 · 绿词记忆（同一输入学过几条时怎么排）。
//!
//! 守护场景（既定规则：「“统一做法”还是“同一做法”这两个词都是合理的，需要结合上下文
//! 去判断，判断不了就交给用户选择」）：
//! - 启动恢复 green_memo 的截断在并列处不随机；
//! - 同一输入学过两条绿词：两条并排占前两位，每次启动排位一致（两条召回路径都成立）；
//! - 谁在前看用户自己的证据：上文关联、学过的次数；没有证据时顺序固定。
//!
//! mod.rs 用 `#[cfg(test)] mod tests_green_memo;` 加载（分号形式从文件加载）。
//! `use super::*` 仍指向 engine mod，测试访问 engine 的 pub 项不变。

use super::*;

/// 同一输入学过两条同音绿词的测试库（守护用）：词库 统一 / 同一 / 做法，
/// 输入 `tongyizuofa` 下学过「同一做法」「统一做法」各一次。`filler` > 0 时再放
/// filler 个字典序更小、同频的输入，把 `tongyizuofa` 挤出启动恢复的截断线（100），
/// 逼查询走 input_mappings 兜底召回（与绿词提升是两条路径）。
fn two_memo_db(path: &std::path::Path, filler: usize) {
    two_memo_db_counts(path, filler, 1, 1, 1);
}

/// 同上，并指定两条记忆与 filler 各被选过几次（count → user_freq = 1000 + 次数 × 1000）。
fn two_memo_db_counts(
    path: &std::path::Path,
    filler: usize,
    count_tongyi: u32,
    count_tongyi2: u32,
    filler_count: u32,
) {
    use crate::storage::{Storage, X1DictWord};
    let mut s = Storage::open(path).unwrap();
    let w = |t: &str, p: &str, f: i64| X1DictWord {
        simplified: t.into(),
        pinyin: p.into(),
        freq: f,
        ..Default::default()
    };
    s.import_x1dict_batch(&[
        w("统一", "tong yi", 5696),
        w("同一", "tong yi", 2001),
        w("做法", "zuo fa", 2637),
    ])
    .unwrap();
    let mut maps: Vec<(String, String, u32)> = (0..filler)
        .map(|i| {
            (
                format!("aaa{i:04}"),
                format!("填充词条{i:04}"),
                filler_count,
            )
        })
        .collect();
    maps.push(("tongyizuofa".into(), "同一做法".into(), count_tongyi));
    maps.push(("tongyizuofa".into(), "统一做法".into(), count_tongyi2));
    s.replace_input_mappings(&maps).unwrap();
    s.replace_counts(&[("同一做法".into(), 2), ("统一做法".into(), 2)])
        .unwrap();
}

/// 同 `two_memo_db_counts`，但「统一」「同一」词频接近（3000 / 2800），整句解码开了第二
/// 绿词时会把两条路径都产出——两条记忆于是都已在候选里，且解码顺序（统一做法 在前）
/// 与学过的次数（同一做法 3 次 > 统一做法 1 次）相反。filler 学过 4 次把目标输入挤出
/// 启动恢复的截断线，查询走兜底召回。
fn two_memo_db_both_in_place(path: &std::path::Path) {
    use crate::storage::{Storage, X1DictWord};
    let mut s = Storage::open(path).unwrap();
    let w = |t: &str, p: &str, f: i64| X1DictWord {
        simplified: t.into(),
        pinyin: p.into(),
        freq: f,
        ..Default::default()
    };
    s.import_x1dict_batch(&[
        w("统一", "tong yi", 3000),
        w("同一", "tong yi", 2800),
        w("做法", "zuo fa", 2637),
    ])
    .unwrap();
    let mut maps: Vec<(String, String, u32)> = (0..120)
        .map(|i| (format!("aaa{i:04}"), format!("填充词条{i:04}"), 4))
        .collect();
    maps.push(("tongyizuofa".into(), "同一做法".into(), 3));
    maps.push(("tongyizuofa".into(), "统一做法".into(), 1));
    s.replace_input_mappings(&maps).unwrap();
    s.replace_counts(&[("同一做法".into(), 2), ("统一做法".into(), 2)])
        .unwrap();
}

/// 守护：兜底召回路径上两条记忆都已在候选里时，仍按学过的次数排、并排在前两位。
/// 此前在场条目一律不动：两条都在场就由解码顺序说了算——学得少的「统一做法」恰好是
/// 解码最优，占着首位。挪位还有一处算术要守住：从当前位置之前挪走一条后，「紧跟前一条」
/// 的位置要减一，否则第二条又被短词隔开（同一做法 / 统一 / 统一做法）。
#[test]
fn test_green_memo_two_entries_recover_reorders_in_place() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_two_inplace_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    two_memo_db_both_in_place(&tmp);
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    assert!(
        !engine.green_memo.contains_key("tongyizuofa"),
        "构造失效：tongyizuofa 应被挤出 green_memo（实际 {} 个 key）",
        engine.green_memo.len()
    );
    engine.set_second_green_enabled(true);
    let cands = engine.process("tongyizuofa");
    // 前置：两条都是整句解码产出的（都在场），不是召回时插入的
    let both_from_dp = cands
        .iter()
        .take(6)
        .filter(|c| {
            c.is_sentence && (c.text.as_ref() == "同一做法" || c.text.as_ref() == "统一做法")
        })
        .all(|c| c.sentence_score != 0);
    assert!(
        both_from_dp,
        "构造失效：两条都应来自整句解码，实际: {:?}",
        cands
            .iter()
            .take(4)
            .map(|c| (&*c.text, c.sentence_score))
            .collect::<Vec<_>>()
    );
    let top: Vec<String> = cands.iter().take(3).map(|c| c.text.to_string()).collect();
    assert_eq!(
        top[..2].to_vec(),
        vec!["同一做法", "统一做法"],
        "两条都在场时应按学过的次数排、并排在前两位，实际: {top:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 守护：同一输入学过两条绿词，学得多的在前——两条召回路径都要成立
/// （`test_mapping_recall_strength_order` 只在会话内覆盖了绿词提升路径）。
/// 两条都在场的情形见下一个测试。
#[test]
fn test_green_memo_two_entries_more_picks_first_on_both_paths() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_two_counts_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    // 绿词提升路径：「同一做法」3 次，「统一做法」1 次（整句解码的最优是后者）
    two_memo_db_counts(&tmp, 0, 3, 1, 1);
    let top: Vec<String> = Engine::new_with_db(tmp.to_str().unwrap())
        .unwrap()
        .process("tongyizuofa")
        .iter()
        .take(3)
        .map(|c| c.text.to_string())
        .collect();
    assert_two_memo_adjacent(&top[..2], "绿词提升路径");
    assert_eq!(
        top.first().map(String::as_str),
        Some("同一做法"),
        "绿词提升路径：学得多的「同一做法」应排首位，实际: {top:?}"
    );

    // 兜底召回路径：filler 学过 4 次，把 tongyizuofa 挤出启动恢复的截断线
    two_memo_db_counts(&tmp, 120, 3, 1, 4);
    let probe = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    assert!(
        !probe.green_memo.contains_key("tongyizuofa"),
        "构造失效：tongyizuofa 应被挤出 green_memo（实际 {} 个 key）",
        probe.green_memo.len()
    );
    let top: Vec<String> = probe
        .process("tongyizuofa")
        .iter()
        .take(3)
        .map(|c| c.text.to_string())
        .collect();
    assert_two_memo_adjacent(&top[..2], "兜底召回路径");
    assert_eq!(
        top.first().map(String::as_str),
        Some("同一做法"),
        "兜底召回路径：学得多的「同一做法」应排首位，实际: {top:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 反复从同一份库重建引擎，取 `tongyizuofa` 的前 8 个候选。
fn two_memo_tops(path: &std::path::Path, rounds: usize) -> Vec<Vec<String>> {
    (0..rounds)
        .map(|_| {
            let e = Engine::new_with_db(path.to_str().unwrap()).unwrap();
            e.process("tongyizuofa")
                .iter()
                .take(8)
                .map(|c| c.text.to_string())
                .collect()
        })
        .collect()
}

/// 守护：同一输入下两条同音绿词，走绿词提升路径时两条都可达，且排位每次启动一致。
/// 修复前条目的 push 顺序取自 HashMap 迭代，消费端按 user_freq、
/// recent_score 排序都平局 → 谁被提到首位每次重启随机（实测 tongyizuofa：
/// 「同一做法」「统一做法」「统一」三种首选都出现过）。
#[test]
fn test_green_memo_two_entries_same_input_lift_stable() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_two_lift_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    two_memo_db(&tmp, 0);
    let tops = two_memo_tops(&tmp, 8);
    for (i, top) in tops.iter().enumerate() {
        assert_two_memo_adjacent(&top[..2], &format!("第 {i} 次启动"));
    }
    assert_eq!(
        tops.iter().filter(|t| *t != &tops[0]).count(),
        0,
        "同一份库多次启动，候选排位应一致（实际出现多种: {:?}）",
        tops
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 守护：同一输入下两条同音绿词，走兜底召回路径时两条都必须可达。
/// 修复前兜底路径的「同拼音碎拼清理」把另一条记忆也当碎拼：处理「同一做法」时
/// 清掉 DP 的「统一做法」，处理「统一做法」时又清掉刚插入的「同一做法」，最后
/// 只剩一条，剩哪条看顺序。
#[test]
fn test_green_memo_two_entries_same_input_recover_keeps_both() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_two_recover_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    two_memo_db(&tmp, 120);
    // 前置：目标输入确实落在截断线外（否则测的不是兜底路径）
    let probe = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    assert!(
        !probe.green_memo.contains_key("tongyizuofa"),
        "构造失效：tongyizuofa 应被挤出 green_memo（实际 {} 个 key）",
        probe.green_memo.len()
    );
    let tops = two_memo_tops(&tmp, 8);
    for (i, top) in tops.iter().enumerate() {
        assert_two_memo_adjacent(&top[..2], &format!("第 {i} 次启动"));
    }
    assert_eq!(
        tops.iter().filter(|t| *t != &tops[0]).count(),
        0,
        "同一份库多次启动，候选排位应一致（实际出现多种: {:?}）",
        tops
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 前两位正好是「同一做法」「统一做法」（不分先后）：学过的两条都合理，系统分不出
/// 高下时要并排摆出来让用户选，中间不能隔别的候选（既定规则：两个词都合理，
/// 需要结合上下文判断，判断不了就并排交给用户选）。
fn assert_two_memo_adjacent(head: &[String], when: &str) {
    let mut got: Vec<&str> = head.iter().map(String::as_str).collect();
    got.sort();
    assert_eq!(
        got,
        vec!["同一做法", "统一做法"],
        "{when}：两条绿词应并排占前两位，实际: {head:?}"
    );
}

/// 守护：几条绿词谁在前看上下文——上文与其中一条有强关联（用户 bigram 达到硬规则
/// 阈值）时那条在前（见 `assert_two_memo_adjacent`）。没有上下文证据
/// 时顺序固定：「统一做法」在前（整句解码的最优路径）。
#[test]
fn test_green_memo_two_entries_context_decides_order() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_two_ctx_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    two_memo_db(&tmp, 0);

    // 没有上下文：顺序固定，整句解码的最优「统一做法」在前
    let engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    let top: Vec<String> = engine
        .process("tongyizuofa")
        .iter()
        .take(2)
        .map(|c| c.text.to_string())
        .collect();
    assert_eq!(
        top,
        vec!["统一做法", "同一做法"],
        "无上下文时的顺序: {top:?}"
    );

    // 用户多次在「保持」之后选「同一做法」→ 上文是「保持」时它在前
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    engine.learn("保持", "bao chi");
    let written = engine.record_word_bigram_weighted("保持", "同一做法", 3);
    assert!(written >= 3, "强关联应写到阈值 3（实际 {written}）");
    engine.commit("baochi", "保持", Some("bao chi"), true);
    let top: Vec<String> = engine
        .process("tongyizuofa")
        .iter()
        .take(3)
        .map(|c| c.text.to_string())
        .collect();
    assert_two_memo_adjacent(&top[..2], "上文「保持」");
    assert_eq!(
        top.first().map(String::as_str),
        Some("同一做法"),
        "上文与「同一做法」有强关联，它应排首位，实际: {top:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 守护：恢复截断在并列处不随机。恢复只按 user_freq 降序留前 100 个
/// 输入，同频并列的输入若保持 HashMap 的迭代顺序再截断，每次启动留下哪些就是随机
/// 的（实测中 3000 档 107 个输入争 73 个名额）——落到线外的输入查询时改走
/// input_mappings 兜底召回，同一输入的首选每次重启都可能变。同一份库多次启动，
/// 保留的 key 集合必须一致。
#[test]
fn test_green_memo_recovery_truncate_deterministic() {
    use std::fs;

    let dir = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_det_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("gm.db");

    // 250 条同频映射（count=1）：留哪 100 个完全由并列顺序决定
    {
        let mut s = crate::storage::Storage::open(&db_path).unwrap();
        let entries: Vec<(String, String, u32)> = (0..250)
            .map(|i| (format!("input{}", i), format!("组合词语{}", i), 1))
            .collect();
        s.replace_input_mappings(&entries).unwrap();
    }

    let keyset = || {
        let mut keys: Vec<String> = Engine::new_with_db(db_path.to_str().unwrap())
            .unwrap()
            .green_memo
            .into_keys()
            .collect();
        keys.sort();
        keys
    };
    let first = keyset();
    assert_eq!(first.len(), 100, "恢复应截断到 MAX/2 = 100");
    for round in 0..5 {
        assert_eq!(
            keyset(),
            first,
            "同一份库第 {round} 次重新启动，保留的绿词输入集合变了"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

/// 「学过的绿词 vs 没学过的同长整词」测试库：输入 `tongyizuofa` 下词库有整词「同意做法」
/// （9000，远高于拼出来的「统一做法」），用户学过「统一做法」2 次。`filler` > 0 时把目标输入
/// 挤出启动恢复的截断线，查询走兜底召回。
fn learned_vs_word_db(path: &std::path::Path, filler: usize) {
    use crate::storage::{Storage, X1DictWord};
    let mut s = Storage::open(path).unwrap();
    let w = |t: &str, p: &str, f: i64| X1DictWord {
        simplified: t.into(),
        pinyin: p.into(),
        freq: f,
        ..Default::default()
    };
    s.import_x1dict_batch(&[
        w("统一", "tong yi", 3000),
        w("同一", "tong yi", 2800),
        w("做法", "zuo fa", 2637),
        w("同意做法", "tong yi zuo fa", 9000),
        w("采取", "cai qu", 3000),
    ])
    .unwrap();
    let mut maps: Vec<(String, String, u32)> = (0..filler)
        .map(|i| (format!("aaa{i:04}"), format!("填充词条{i:04}"), 4))
        .collect();
    maps.push(("tongyizuofa".into(), "统一做法".into(), 2));
    s.replace_input_mappings(&maps).unwrap();
    s.replace_counts(&[("统一做法".into(), 2)]).unwrap();
}

fn top_texts(engine: &mut Engine, input: &str, n: usize) -> Vec<String> {
    engine
        .process(input)
        .iter()
        .take(n)
        .map(|c| c.text.to_string())
        .collect()
}

/// 守护：学过的绿词排在没学过的同长词库整词之前——两条召回路径都要成立（既定规则：
/// 学过的词在排序上是优先的，但依然需要考虑上下文关联的置信度）。此前
/// 同长整词在场时绿词一律不抢首位，学过的只保证「展示」：`shejishi` 学过「设计室」2 次，
/// 仍排在没学过的「设计师」后面。
#[test]
fn test_learned_green_precedes_unlearned_same_length_word() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_learned_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for (filler, label) in [(0usize, "绿词提升路径"), (120usize, "兜底召回路径")] {
        learned_vs_word_db(&tmp, filler);
        let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
        assert_eq!(
            engine.green_memo.contains_key("tongyizuofa"),
            filler == 0,
            "{label}：构造失效（green_memo 是否含目标输入与预期相反）"
        );
        let top = top_texts(&mut engine, "tongyizuofa", 3);
        assert_eq!(
            top[..2].to_vec(),
            vec!["统一做法", "同意做法"],
            "{label}：学过的「统一做法」应排在没学过的「同意做法」之前，实际: {top:?}"
        );
    }

    let _ = std::fs::remove_file(&tmp);
}

/// 守护：学过的优先不是无条件的——没学过的候选与上一上屏词的关联明显更强（强
/// bigram 达到硬规则阈值）时，它在前，学过的紧跟其后（既定规则同上）。没有
/// 这层关联时顺序照旧由学过的优先。
#[test]
fn test_learned_green_yields_to_stronger_context_link() {
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_learned_ctx_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for (filler, label) in [(0usize, "绿词提升路径"), (120usize, "兜底召回路径")] {
        learned_vs_word_db(&tmp, filler);
        let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
        engine.learn("采取", "cai qu");
        // 用户多次在「采取」之后选「同意做法」：与上文强关联
        let written = engine.record_word_bigram_weighted("采取", "同意做法", 3);
        assert!(
            written >= 3,
            "{label}：强关联应写到阈值 3（实际 {written}）"
        );

        // 上文与两条都无关联时：学过的在前
        engine.commit("baochi", "保持", Some("bao chi"), true);
        let top = top_texts(&mut engine, "tongyizuofa", 2);
        assert_eq!(
            top,
            vec!["统一做法", "同意做法"],
            "{label}：上文无关联时学过的应在前，实际: {top:?}"
        );

        // 上文「采取」与「同意做法」强关联：它在前，学过的紧跟其后
        engine.commit("caiqu", "采取", Some("cai qu"), true);
        let top = top_texts(&mut engine, "tongyizuofa", 3);
        assert_eq!(
            top[..2].to_vec(),
            vec!["同意做法", "统一做法"],
            "{label}：上文与「同意做法」强关联时它应在前、学过的紧跟其后，实际: {top:?}"
        );
    }

    let _ = std::fs::remove_file(&tmp);
}

/// 守护：被用户拉黑的句子不占绿词名额（行为回放发现）。整句
/// 解码只出一条绿词时，若最优路径正好是用户删过的句子（`remove` 过），旧实现只把它
/// 降到末尾——名额已被它占掉，第二优的正确句子根本没产出，这个输入下一个绿词都没有
/// （实测 `zuotubiaozhu`：用户删过「做图标注」，搭配计数变化后它成了最优，「作图标注」
/// 随之消失）。拉黑的句子仍保可达（在末尾，可再选复活）。
#[test]
fn test_removed_sentence_does_not_take_green_slot() {
    use crate::storage::{Storage, X1DictWord};
    let tmp = crate::test_tmp::dir().join(format!(
        "x1pinyin_gm_removed_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    {
        let mut s = Storage::open(&tmp).unwrap();
        let w = |t: &str, p: &str, f: i64| X1DictWord {
            simplified: t.into(),
            pinyin: p.into(),
            freq: f,
            ..Default::default()
        };
        // 「做图」词频高于「作图」→ 整句解码的最优是「做图标注」
        s.import_x1dict_batch(&[
            w("作图", "zuo tu", 100),
            w("做图", "zuo tu", 300),
            w("左图", "zuo tu", 50),
            w("标注", "biao zhu", 1231),
        ])
        .unwrap();
    }
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    // 对照：没拉黑时最优就是「做图标注」
    let top: Vec<String> = top_texts(&mut engine, "zuotubiaozhu", 2);
    assert_eq!(
        top,
        vec!["做图标注", "做图"],
        "构造失效：最优应是「做图标注」，实际: {top:?}"
    );

    // 用户删掉「做图标注」：第二优的「作图标注」应顶上来，被删的仍在候选里
    engine.remove("做图标注");
    let cands = engine.process("zuotubiaozhu");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(
        texts.first().copied(),
        Some("作图标注"),
        "拉黑「做图标注」后绿词名额应由「作图标注」接上，实际前 3: {:?}",
        &texts[..3.min(texts.len())]
    );
    assert!(
        texts.contains(&"做图标注"),
        "被删的句子应仍可达（末尾保活），实际: {texts:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}
