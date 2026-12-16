//! Engine 测试 · 发音营救候选的排位。
//!
//! 守护场景（案例：输入 meimaobin，首选是硬拼的「美貌斌」，「没毛病」被压在第 2）：
//! 发音营救已经判定「另一种读法明显更合理」，排位却一律在绿词后面。规则是排位跟产出
//! 依据走——依据为「字面读法不成立」的营救候选排到拼凑绿词前面；首条绿词是用户学过的
//! 除外；首位不是绿词时保持旧位。
//!
//! 词库用构造式小库（不依赖种子的偶然状态）；最后一个用例在种子副本上
//! 只断言机制关系。
//!
//! mod.rs 用 `#[cfg(test)] mod tests_phonetic_rescue_ranking;` 加载。

use super::*;
use crate::storage::{Storage, X1DictWord};
use std::path::PathBuf;

fn scratch(tag: &str) -> PathBuf {
    crate::test_tmp::dir().join(format!(
        "x1_rescue_rank_{tag}_{}_{}",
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

/// 「没 + 毛病」之间给一条用户搭配（没→毛病 5），让变体读法 [mei, mao, bing] 的
/// 搭配证据过门槛（≥3），而字面 [mei, mao, bin] 拼出的「美貌 + 斌」证据为 0。
fn meimaobing_db(path: &std::path::Path) {
    let mut s = Storage::open(path).unwrap();
    s.import_x1dict_batch(&[
        word("没", "mei", 9760),
        word("美貌", "mei mao", 1070),
        word("斌", "bin", 1000),
        word("毛病", "mao bing", 969),
        word("毛", "mao", 5000),
        word("病", "bing", 5000),
    ])
    .unwrap();
}

/// 没打完的最后一个字母（bin → bing）：补全后的整句排到硬拼绿词前面，绿词仍在。
#[test]
fn test_extension_reading_outranks_fragment_green() {
    let tmp = scratch("ext");
    meimaobing_db(&tmp);
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    let written = engine.record_word_bigram_weighted("没", "毛病", 5);
    assert!(written >= 3, "搭配证据要过门槛（实际写入 {written}）");

    let cands = engine.process("meimaobin");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(
        texts.first().copied(),
        Some("没毛病"),
        "还没打完的「没毛病」应排第一，实际: {texts:?}"
    );
    assert!(
        cands[0].is_correction && !cands[0].is_sentence,
        "它仍是营救给的纠错候选: {:?}",
        cands[0]
    );
    assert_eq!(
        texts.get(1).copied(),
        Some("美貌斌"),
        "硬拼的绿词退到其后、仍然可达，实际: {texts:?}"
    );
    assert!(cands[1].is_sentence, "第二位应仍是绿词: {:?}", cands[1]);

    // 对照：打完之后本来就是你想要的顺序
    let full_c = engine.process("meimaobing");
    let full: Vec<&str> = full_c.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(full.first().copied(), Some("没毛病"), "实际: {full:?}");

    let _ = std::fs::remove_file(&tmp);
}

/// 用户在这个输入下学过的绿词优先：不让给「另一种读法更合理」的推断。
#[test]
fn test_learned_green_stays_ahead_of_rescue() {
    let tmp = scratch("learned");
    meimaobing_db(&tmp);
    {
        let mut s = Storage::open(&tmp).unwrap();
        s.replace_input_mappings(&[("meimaobin".into(), "美貌斌".into(), 2)])
            .unwrap();
        s.replace_counts(&[("美貌斌".into(), 2)]).unwrap();
    }
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    engine.record_word_bigram_weighted("没", "毛病", 5);

    let cands = engine.process("meimaobin");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(
        texts.first().copied(),
        Some("美貌斌"),
        "学过的绿词应留在第一，实际: {texts:?}"
    );
    assert_eq!(
        texts.get(1).copied(),
        Some("没毛病"),
        "营救候选紧跟其后，实际: {texts:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 字面三个单字硬拼的绿词，同样让位给「字面没有任何整词」时产出的词库整词。
#[test]
fn test_fragment_green_yields_to_rescued_dictionary_word() {
    let tmp = scratch("word");
    {
        let mut s = Storage::open(&tmp).unwrap();
        s.import_x1dict_batch(&[
            word("中国人", "zhong guo ren", 2266),
            word("中国", "zhong guo", 8534),
            word("国人", "guo ren", 1389),
            word("总", "zong", 5000),
            word("宗", "zong", 1000),
            word("国", "guo", 6000),
            word("人", "ren", 9000),
        ])
        .unwrap();
    }
    let engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    let cands = engine.process("zongguoren");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert!(
        texts.iter().take(4).any(|t| cands
            .iter()
            .find(|c| c.text.as_ref() == *t)
            .is_some_and(|c| c.is_sentence)),
        "构造失效：字面应能拼出三个单字的绿词，实际: {texts:?}"
    );
    assert_eq!(
        texts.first().copied(),
        Some("中国人"),
        "字面没有任何整词时，变体命中的词库整词应排在硬拼绿词前面，实际: {texts:?}"
    );
    assert!(
        cands[0].is_correction,
        "它仍是营救给的纠错候选: {:?}",
        cands[0]
    );

    // 对照：首位不是绿词（两个音节拼不出绿词，首位是单字）→ 保持旧位
    let cands = engine.process("zongguo");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert!(
        !cands[0].is_correction && !cands[0].is_sentence,
        "中途态的首位应是字面候选，实际: {:?}",
        cands[0]
    );
    assert_eq!(
        texts.get(1).copied(),
        Some("中国"),
        "营救候选仍紧随其后，实际: {texts:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 种子副本上的真实案例：只断言机制关系——营救给出的「没毛病」若出现，必须在所有
/// 绿词前面（它是否产出取决于种子的搭配数据，不钉死）。
#[test]
fn test_meimaobin_rescue_ahead_of_green_on_seed() {
    let seed = super::tests_query::seed_copy("rescue_rank");
    let engine = Engine::new_with_db(&seed).unwrap();
    let cands = engine.process("meimaobin");
    if let Some(pos) = cands
        .iter()
        .position(|c| c.text.as_ref() == "没毛病" && c.is_correction)
    {
        let green = cands.iter().position(|c| c.is_sentence);
        assert!(
            green.is_none_or(|g| pos < g),
            "营救给出的「没毛病」应排在绿词前面：没毛病 @{pos}，首条绿词 @{green:?}；实际: {:?}",
            cands.iter().take(4).map(|c| &*c.text).collect::<Vec<_>>()
        );
    }
}

/// 对照：同样只差最后一个字母（jian → jiang）、变体的搭配证据也达标，但末音节上
/// 本身就有常用字（见 7680）——用户打 jian 多半就是要它，不提前。评测集里
/// 「年底见 → 年底将」就是这样被挡住的。
#[test]
fn test_extension_does_not_outrank_when_last_syllable_has_common_char() {
    let tmp = scratch("noext");
    {
        let mut s = Storage::open(&tmp).unwrap();
        s.import_x1dict_batch(&[
            word("年底", "nian di", 2850),
            word("见", "jian", 7680),
            word("将", "jiang", 5900),
            word("年", "nian", 6000),
            word("底", "di", 5000),
        ])
        .unwrap();
    }
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    // 变体「年底 + 将」有搭配证据，字面「年底 + 见」没有
    let written = engine.record_word_bigram_weighted("年底", "将", 5);
    assert!(written >= 3, "搭配证据要过门槛（实际写入 {written}）");

    let cands = engine.process("niandijian");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert!(
        cands
            .iter()
            .take(4)
            .any(|c| c.text.as_ref() == "年底将" && c.is_correction),
        "构造失效：营救应产出橙色的「年底将」，实际: {texts:?}"
    );
    assert!(
        cands
            .iter()
            .take(4)
            .any(|c| c.text.as_ref() == "年底见" && c.is_sentence),
        "构造失效：字面应拼出绿词「年底见」，实际: {texts:?}"
    );
    assert_eq!(
        texts.first().copied(),
        Some("年底见"),
        "末音节上有常用字时不该让位，实际: {texts:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// 种子副本上的对照：评测句 niandijian 的首选必须仍是「年底见」——评测集里唯一一个
/// 「只差最后一个字母且补全读法路径分更高」的句子，靠「jian 上有常用字」挡住。
#[test]
fn test_niandijian_keeps_literal_reading_on_seed() {
    let seed = super::tests_query::seed_copy("rescue_rank_niandi");
    let engine = Engine::new_with_db(&seed).unwrap();
    let cands = engine.process("niandijian");
    assert_eq!(
        cands.first().map(|c| c.text.as_ref()),
        Some("年底见"),
        "实际: {:?}",
        cands.iter().take(3).map(|c| &*c.text).collect::<Vec<_>>()
    );
}

/// 字面已有同跨度整词时，句级营救不触发（案例 `weifafanzui`：首选
/// 「违法犯罪」是对的，第 2 位却出了橙词「未发放最」）。
///
/// 复刻现场：字面是 4 字整词「违法犯罪」——不是整句、没有内部搭配边，旧条件的字面
/// 基线只统计整句候选，于是基线 0/0，落进「字面无整句」的最宽松分支；变体读法
/// fan→fang 拼出的「未发放最」只有半覆盖的弱链接（未发→放 有、放→最 无），照样放行。
fn weifafanzui_db(path: &std::path::Path) {
    let mut s = Storage::open(path).unwrap();
    s.import_x1dict_batch(&[
        word("违法犯罪", "wei fa fan zui", 1424),
        word("未发", "wei fa", 900),
        word("放", "fang", 3000),
        word("最", "zui", 8000),
        word("未", "wei", 1000),
        word("发", "fa", 6000),
    ])
    .unwrap();
}

#[test]
fn test_literal_whole_word_blocks_sentence_rescue() {
    let tmp = scratch("litword");
    weifafanzui_db(&tmp);
    let mut engine = Engine::new_with_db(tmp.to_str().unwrap()).unwrap();
    // 变体读法 [未发][放][最] 的内部链接：未发→放 5（放→最 0 = 半覆盖）
    let written = engine.record_word_bigram_weighted("未发", "放", 5);
    assert!(written >= 3, "搭配证据要过门槛（实际写入 {written}）");

    let cands = engine.process("weifafanzui");
    let texts: Vec<&str> = cands.iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(
        texts.first().copied(),
        Some("违法犯罪"),
        "字面整词应排第一，实际: {texts:?}"
    );
    assert!(
        !texts.iter().take(6).any(|t| *t == "未发放最"),
        "字面已有同跨度整词时不应产出句级营救橙词「未发放最」，实际: {texts:?}"
    );
    assert!(
        !cands.iter().take(6).any(|c| c.is_correction),
        "前 6 位不应有任何橙词，实际: {:?}",
        cands.iter().take(6).collect::<Vec<_>>()
    );

    let _ = std::fs::remove_file(&tmp);
}
