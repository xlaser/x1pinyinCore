//! Engine 测试 · 固化的读音必须是完整全拼。
//!
//! 守护场景（既定规则：按 Shift+数字自学习固化的绿词必须保留完整拼音，不使用输入时
//! 可能混合简拼的编码；需要不完整、不规范的拼音编码时可采用自定义短语方式）：
//! - 混合简拼输入（`junzixiey`）打出的绿词，候选自带的读音是按键串切分
//!   （`jun zi xie y`）。固化、绿词记忆、拆词学习拿到的一律是补全后的完整读音
//!   （`jun zi xie yi`）；
//! - 用户词库里已有的坏读音行，装载时补全并回写；
//! - 手动造词、词库导入同一条规则；补不出完整读音的不写入。
//!
//! 词库用构造式小库。
//!
//! mod.rs 用 `#[cfg(test)] mod tests_full_reading;` 加载。

use super::*;
use crate::storage::{Storage, X1DictWord};
use std::path::PathBuf;

fn scratch(tag: &str) -> PathBuf {
    crate::test_tmp::dir().join(format!(
        "x1_full_reading_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn word(t: &str, p: &str, f: i64) -> X1DictWord {
    X1DictWord {
        simplified: t.into(),
        pinyin: p.into(),
        freq: f,
        ..Default::default()
    }
}

/// 「君子协议」不是词库整词，但「君子」「协议」是——整句解码能把它拼出来；
/// 多音字各给两个读音（长 chang/zhang、重 zhong/chong、还 hai/huan）。
fn reading_db(path: &std::path::Path) {
    let mut s = Storage::open(path).unwrap();
    s.import_x1dict_batch(&[
        word("君", "jun", 3000),
        word("子", "zi", 6000),
        word("协", "xie", 2000),
        word("议", "yi", 2500),
        word("君子", "jun zi", 2000),
        word("协议", "xie yi", 2600),
        word("长", "chang", 5000),
        word("长", "zhang", 2500),
        word("阳", "yang", 4000),
        word("重阳", "chong yang", 1500),
        word("重", "zhong", 5000),
        word("重", "chong", 2000),
        word("量", "liang", 3000),
        word("重量", "zhong liang", 2000),
        word("西", "xi", 4000),
        word("安", "an", 3000),
        word("西安", "xi an", 1800),
        // 静态音节表外的罕见读音：词库里确有「嗲读 dia」，算完整读音
        word("嗲", "dia", 900),
        word("声", "sheng", 5000),
        word("嗲声", "dia sheng", 800),
    ])
    .unwrap();
}

fn open(path: &std::path::Path) -> Engine {
    let engine = Engine::new_with_db(path.to_str().unwrap()).unwrap();
    engine
}

fn readings(engine: &Engine, text: &str) -> Vec<String> {
    engine.user_words_pinyins_for_test(text).unwrap_or_default()
}

/// DB 里该词实际存的读音行（绕过内存，看落盘结果）。
fn db_readings(path: &std::path::Path, text: &str) -> Vec<String> {
    let s = Storage::open(path).unwrap();
    let mut out: Vec<String> = s
        .load_user_words()
        .unwrap()
        .into_iter()
        .filter(|(t, _, _)| t == text)
        .map(|(_, p, _)| p)
        .collect();
    out.sort();
    out
}

/// 混合简拼 + Shift+数字固化：读音补成完整全拼；全拼、原简拼都打得到。
#[test]
fn test_solidify_with_abbreviated_input_stores_full_pinyin() {
    let tmp = scratch("solidify");
    reading_db(&tmp);
    let mut engine = open(&tmp);

    // 复现案例：引擎给「君子协议」带的读音就是按键串切分
    let cands = engine.process("junzixiey");
    let cand = cands
        .iter()
        .find(|c| c.text.as_ref() == "君子协议")
        .expect("构造失效：混合简拼应拼出「君子协议」");
    assert_eq!(
        cand.pinyin.as_ref(),
        "jun zi xie y",
        "构造失效：候选读音应带简拼段"
    );

    engine.commit_with_solidify("junzixiey", "君子协议", Some(&cand.pinyin), true, true);
    assert_eq!(
        readings(&engine, "君子协议"),
        vec!["jun zi xie yi".to_string()],
        "固化的读音必须是完整全拼"
    );

    // 全拼打得出来，且是白词（不再是拼出来的绿词）
    let full = engine.process("junzixieyi");
    assert_eq!(
        full.first().map(|c| c.text.as_ref()),
        Some("君子协议"),
        "实际: {:?}",
        full.iter().take(3).map(|c| &*c.text).collect::<Vec<_>>()
    );
    assert!(!full[0].is_sentence, "固化后应是白词: {:?}", full[0]);
    // 原来的简拼照样打得到
    let abbr = engine.process("junzixiey");
    assert_eq!(
        abbr.first().map(|c| c.text.as_ref()),
        Some("君子协议"),
        "实际: {:?}",
        abbr.iter().take(3).map(|c| &*c.text).collect::<Vec<_>>()
    );

    engine.flush().unwrap();
    assert_eq!(
        db_readings(&tmp, "君子协议"),
        vec!["jun zi xie yi".to_string()],
        "落盘的读音行"
    );

    // 重启后仍是完整读音
    let engine2 = open(&tmp);
    assert_eq!(
        readings(&engine2, "君子协议"),
        vec!["jun zi xie yi".to_string()]
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 普通数字键选绿词（不固化）：不进用户词库照旧，但绿词记忆带的读音是完整的。
#[test]
fn test_plain_pick_keeps_green_out_of_user_words_with_full_reading() {
    let tmp = scratch("plain");
    reading_db(&tmp);
    let mut engine = open(&tmp);

    engine.commit("junzixiey", "君子协议", Some("jun zi xie y"), true);
    assert!(
        readings(&engine, "君子协议").is_empty(),
        "普通选择不固化: {:?}",
        readings(&engine, "君子协议")
    );
    let memo = engine.green_memo_reading_for_test("junzixiey", "君子协议");
    assert_eq!(
        memo.as_deref(),
        Some("jun zi xie yi"),
        "绿词记忆的读音必须是完整全拼"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 补全时用户敲的全拼段原样保留；简拼段按词库读音补，多音字靠声母和成词定音。
#[test]
fn test_completion_keeps_typed_syllables_and_resolves_polyphones() {
    let tmp = scratch("resolve");
    reading_db(&tmp);
    let engine = open(&tmp);
    let cases = [
        ("junzixiey", "君子协议", "jun zi xie yi"),
        ("junzixie", "君子协", "jun zi xie"),
        ("jzxy", "君子协议", "jun zi xie yi"),
        ("chy", "重阳", "chong yang"),
        ("zl", "重量", "zhong liang"),
        ("zhongl", "重量", "zhong liang"),
        ("xian", "西安", "xi an"),
        // 罕见音节（不在静态音节表里）：词库有这个读音就算完整，能补也能存
        ("d sheng", "嗲声", "dia sheng"),
        ("dia sheng", "嗲声", "dia sheng"),
        // 全拼读法本来完整 → 一个字都不动，也不查词库（硬拼的「美貌斌」仍记 bin）
        ("mei mao bin", "美貌斌", "mei mao bin"),
        ("mei mao bing", "没毛病", "mei mao bing"),
    ];
    for (keys, text, want) in cases {
        let got = engine.full_reading_for_test(keys, text);
        assert_eq!(got.as_deref(), Some(want), "输入 {keys} + {text}");
    }

    let _ = std::fs::remove_file(&tmp);
}

/// 补不出完整读音（键串与文本对不上）→ 原值返回，由写入端拒绝。
#[test]
fn test_completion_failure_returns_original() {
    let tmp = scratch("fail");
    reading_db(&tmp);
    let engine = open(&tmp);
    // 「议」没有 w 开头的读音
    assert_eq!(
        engine
            .full_reading_for_test("jun zi xie w", "君子协议")
            .as_deref(),
        Some("jun zi xie w")
    );
    // 字数≠音节数（历史错位形态）
    assert_eq!(
        engine.full_reading_for_test("xi guan", "习惯惯").as_deref(),
        Some("xi guan")
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 用户词库里已有的坏读音行：装载时补全，下一次落盘把坏行换掉。
#[test]
fn test_bad_reading_rows_repaired_on_load() {
    let tmp = scratch("repair");
    reading_db(&tmp);
    {
        let mut s = Storage::open(&tmp).unwrap();
        s.upsert_user_words_batch(&[
            ("君子协议".into(), "jun zi xie y".into(), 3),
            ("重阳".into(), "c y".into(), 1),
            ("西安".into(), "xi an".into(), 5),
        ])
        .unwrap();
    }
    assert_eq!(
        db_readings(&tmp, "君子协议"),
        vec!["jun zi xie y".to_string()],
        "构造失效：坏行应已写入"
    );

    let mut engine = open(&tmp);
    assert_eq!(
        readings(&engine, "君子协议"),
        vec!["jun zi xie yi".to_string()]
    );
    assert_eq!(readings(&engine, "重阳"), vec!["chong yang".to_string()]);
    assert_eq!(
        readings(&engine, "西安"),
        vec!["xi an".to_string()],
        "合法读音不动"
    );
    assert_eq!(engine.freq_count_for_test("君子协议"), 3, "学过的次数不变");
    // 修正后的读音在词树里可用
    assert_eq!(
        engine
            .process("junzixieyi")
            .first()
            .map(|c| c.text.as_ref()),
        Some("君子协议")
    );

    engine.flush().unwrap();
    assert_eq!(
        db_readings(&tmp, "君子协议"),
        vec!["jun zi xie yi".to_string()]
    );
    assert_eq!(db_readings(&tmp, "重阳"), vec!["chong yang".to_string()]);
    assert_eq!(db_readings(&tmp, "西安"), vec!["xi an".to_string()]);

    let _ = std::fs::remove_file(&tmp);
}

/// 补不出完整读音的脏行（读音与文本对不上，旧 bug 留下的「关于|yin q」）：装载时
/// 跳过——不让它挂在按键串的词树节点上把错串直出这个词。行保留在 DB。
#[test]
fn test_unrepairable_dirty_row_skipped_on_load() {
    let tmp = scratch("dirty");
    reading_db(&tmp);
    {
        let mut s = Storage::open(&tmp).unwrap();
        s.upsert_user_words_batch(&[
            ("君子协议".into(), "jun zi xie y".into(), 3),
            ("关于".into(), "yin q".into(), 9),
        ])
        .unwrap();
    }
    let engine = open(&tmp);
    assert_eq!(
        readings(&engine, "关于"),
        Vec::<String>::new(),
        "脏行不进内存用户词库"
    );
    let cands = engine.process("yinq");
    assert!(
        cands.iter().all(|c| c.text.as_ref() != "关于"),
        "错串不该直出「关于」: {:?}",
        cands.iter().take(5).map(|c| &*c.text).collect::<Vec<_>>()
    );
    // 能补的照常补
    assert_eq!(
        readings(&engine, "君子协议"),
        vec!["jun zi xie yi".to_string()]
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 手动造词、词库导入、管理器编辑：同一条规则。
#[test]
fn test_learn_import_and_edit_store_full_pinyin() {
    let tmp = scratch("entries");
    reading_db(&tmp);
    let mut engine = open(&tmp);

    engine.learn("君子协议", "jun zi xie y");
    assert_eq!(
        readings(&engine, "君子协议"),
        vec!["jun zi xie yi".to_string()]
    );

    engine.import_user_words(&[("重阳".into(), "c y".into(), 2)], true);
    assert_eq!(readings(&engine, "重阳"), vec!["chong yang".to_string()]);

    engine.update_user_word("西安", "x a", 4);
    assert_eq!(readings(&engine, "西安"), vec!["xi an".to_string()]);

    engine.flush().unwrap();
    assert_eq!(
        db_readings(&tmp, "君子协议"),
        vec!["jun zi xie yi".to_string()]
    );
    assert_eq!(db_readings(&tmp, "重阳"), vec!["chong yang".to_string()]);
    assert_eq!(db_readings(&tmp, "西安"), vec!["xi an".to_string()]);

    let _ = std::fs::remove_file(&tmp);
}

/// 补不出完整读音的，任何入口都写不进用户词库。
#[test]
fn test_unresolvable_reading_is_rejected_everywhere() {
    let tmp = scratch("reject");
    reading_db(&tmp);
    let mut engine = open(&tmp);

    engine.learn("君子协议", "jun zi xie w");
    engine.import_user_words(&[("君子协议".into(), "jun zi xie w".into(), 1)], true);
    engine.update_user_word("君子协议", "jun zi xie w", 1);
    engine.commit_with_solidify("junzixiew", "君子协议", Some("jun zi xie w"), true, true);
    assert!(
        readings(&engine, "君子协议").is_empty(),
        "补不出完整读音的不该入库: {:?}",
        readings(&engine, "君子协议")
    );
    engine.flush().unwrap();
    assert!(db_readings(&tmp, "君子协议").is_empty(), "落盘也不该有");

    let _ = std::fs::remove_file(&tmp);
}

/// 种子副本上的真实案例（本机用户库里扫出的 7 行）：补全结果与人工判断一致。
#[test]
fn test_live_bad_rows_resolve_on_seed() {
    let seed = super::tests_query::seed_copy("full_reading");
    let engine = Engine::new_with_db(&seed).unwrap();
    let cases = [
        ("jun zi xie y", "君子协议", "jun zi xie yi"),
        ("si ren tuan t", "私人团体", "si ren tuan ti"),
        ("dao de yu fa z", "道德与法制", "dao de yu fa zhi"),
        ("fang zhen zheng c", "方针政策", "fang zhen zheng ce"),
        ("tong yi tai w", "统一台湾", "tong yi tai wan"),
        (
            "hai jun hang kong b",
            "海军航空兵",
            "hai jun hang kong bing",
        ),
        ("lu jun hang kong b", "陆军航空兵", "lu jun hang kong bing"),
    ];
    for (keys, text, want) in cases {
        assert_eq!(
            engine.full_reading_for_test(keys, text).as_deref(),
            Some(want),
            "{text} <- {keys}"
        );
    }
    let _ = std::fs::remove_file(&seed);
}
