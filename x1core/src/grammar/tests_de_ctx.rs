//! 的/地/得 槽词级模型单元测试。
//!
//! 守护四点：
//! 1. 行键 = FNV(level 字节 + k1 + \0 + k2)，与入库列一一对应；
//! 2. 四层回退顺序、名动词按名词、OOV 无类 = 无证据；
//! 3. 打分是**相对「的」的后验比**（不是 lift）：该语境下 的 占多数时 地/得
//!    为负，只有真正占优的读法才拿正分；
//! 4. 变体生成的分差门槛与老库回退；原始读法与变体同走 `path_delta`
//!    （对称）；词内末字只用词专属证据，不把「觉得」当槽位。
//!
//! 模型用合成数据（`GrammarModel::default()` + 手工行），不依赖种子内容；
//! 种子端到端见 `engine/tests_de_ctx.rs`。

use super::*;

fn row(m: &mut GrammarModel, level: u8, k1: &str, k2: &str, de: u32, di: u32, de2: u32) {
    m.de_ctx
        .insert(de_ctx_key(level, k1, k2), FuncCounts { de, di, de2 });
}

/// 合成模型：词性表 + 手工行。行数据的比例取自真实语料的典型格。
fn model() -> GrammarModel {
    let mut m = GrammarModel::default();
    for (word, mask, dominant) in [
        ("认真", 4u16, "ad"),
        ("思考", 2, "vn"),
        ("新", 4, "a"),
        ("活动", 2, "vn"),
        ("写", 2, "v"),
        ("字", 1, "n"),
        ("纸", 1, "n"),
        ("滚", 2, "v"),
        ("快", 4, "a"),
        ("干", 2, "v"),
        ("漂亮", 4, "a"),
        ("笑", 2, "v"),
        ("很", 8, "d"),
        ("我", 16, "r"),
        ("累", 4, "a"),
    ] {
        m.insert_pos(word, mask, dominant);
    }
    // lift 表（老库回退路径用）：(a, v) 偏 地，(v, a) 偏 得。
    let mut av = HashMap::new();
    av.insert(
        "v",
        FuncCounts {
            de: 12771,
            di: 3948,
            de2: 163,
        },
    );
    m.func_ctx.insert("a", av);
    let mut va = HashMap::new();
    va.insert(
        "a",
        FuncCounts {
            de: 9381,
            di: 90,
            de2: 1158,
        },
    );
    m.func_ctx.insert("v", va);
    m.total_de = 554844;
    m.total_di = 15870;
    m.total_de2 = 6537;

    row(&mut m, DE_CTX_L2, "认真", "v", 18, 43, 0);
    row(&mut m, DE_CTX_L1, "v", "快", 1, 0, 20);
    row(&mut m, DE_CTX_L3, "写", "字", 10, 0, 0);
    row(&mut m, DE_CTX_L0, "v", "n", 0, 3, 0);
    row(&mut m, DE_CTX_L3, "干", "漂亮", 0, 0, 5);
    row(&mut m, DE_CTX_L0, "a", "n", 0, 5, 0);
    row(&mut m, DE_CTX_L1, "v", "很", 0, 0, 9);
    row(&mut m, DE_CTX_L3, "累", "人", 5, 6, 0);
    row(&mut m, DE_CTX_L1, "a", "人", 0, 2, 0);
    m
}

fn words(s: &[&str]) -> Vec<String> {
    s.iter().map(|x| x.to_string()).collect()
}

fn counts(m: &GrammarModel, prev: &str, next: &str) -> Option<(u32, u32, u32)> {
    m.de_ctx_counts(prev, next).map(|c| (c.de, c.di, c.de2))
}

#[test]
fn test_de_ctx_key_is_fnv_over_level_k1_k2() {
    // 与入库侧（level / k1 / k2 三列）一一对应：手工按字节算一遍 FNV-1a。
    let expected = {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in [3u8]
            .into_iter()
            .chain("新".as_bytes().iter().copied())
            .chain([0u8])
            .chain("活动".as_bytes().iter().copied())
        {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    };
    assert_eq!(de_ctx_key(DE_CTX_L3, "新", "活动"), expected);
    // 层号参与键：同一对词在不同层是不同的行。
    assert_ne!(
        de_ctx_key(DE_CTX_L3, "新", "活动"),
        de_ctx_key(DE_CTX_L2, "新", "活动")
    );
    // k1/k2 之间的 \0 分隔：("a","bc") 与 ("ab","c") 不撞键。
    assert_ne!(
        de_ctx_key(DE_CTX_L3, "a", "bc"),
        de_ctx_key(DE_CTX_L3, "ab", "c")
    );
}

#[test]
fn test_backoff_order_nominal_noun_and_no_evidence() {
    let m = model();
    // L3 缺 → L2 命中（后类取原粗类：名动词 思考 仍是 v）。
    assert_eq!(counts(&m, "认真", "思考"), Some((18, 43, 0)));
    // L3/L2 缺 → L1 命中。
    assert_eq!(counts(&m, "滚", "快"), Some((1, 0, 20)));
    // L3 的 的 行挡住底层判 地 的 L0 行（行为保持裁剪保留的那类行）。
    assert_eq!(counts(&m, "写", "字"), Some((10, 0, 0)));
    // 同一 (v, n) 语境、没有词对行 → 落到 L0。
    assert_eq!(counts(&m, "写", "纸"), Some((0, 3, 0)));
    // 名动词按名词：(新, 活动) 走 L0 的 (a, n) 行，而不是 (a, v)。
    assert_eq!(counts(&m, "新", "活动"), Some((0, 5, 0)));
    // 无任何层的行 = 无证据（不得凭空给 地/得 加分或扣分）。
    assert_eq!(counts(&m, "我", "很"), None);
    assert_eq!(m.de_slot_score("地", "我", "很"), None);
    // 词不在词性表且无回退类：无证据。
    assert_eq!(counts(&m, "龘", "快"), None);
}

#[test]
fn test_score_is_posterior_ratio_not_lift() {
    let m = model();
    // (认真, v)：的 18 / 地 43 —— 地 占七成，得 5 分；的 是基准 0 分。
    assert_eq!(m.de_slot_score("地", "认真", "思考"), Some(5));
    assert_eq!(m.de_slot_score("的", "认真", "思考"), Some(0));
    // 得 在这里几乎不出现：相对 的 强负（钳 −12）。
    assert_eq!(m.de_slot_score("得", "认真", "思考"), Some(-12));
    // (v, 快)：得 占绝对多数 → 满档 +12。
    assert_eq!(m.de_slot_score("得", "滚", "快"), Some(12));
    assert_eq!(m.de_slot_score("的", "滚", "快"), Some(0));
    // 对照 lift：同一份计数下 的 也拿负分、且 地 的分与「的地占比」
    // 无关（lift 除掉了先验）——这是「新的挑战 → 新地挑战」那类错误的来源。
    // 这里只钉住新口径，防止有人把打分改回 lift。
    let lift_de = m.delta_for(
        "的",
        &FuncCounts {
            de: 18,
            di: 43,
            de2: 0,
        },
    );
    let lift_di = m.delta_for(
        "地",
        &FuncCounts {
            de: 18,
            di: 43,
            de2: 0,
        },
    );
    assert_ne!(lift_de, 0, "lift 路径下 的 不为 0（与新口径可区分）");
    assert!(lift_di > 0 && lift_di != 5);
}

#[test]
fn test_variant_list_margin_and_fallback() {
    let mut m = model();
    // 的 → 地：另一读法高出 5 分（≥ 门槛 2）→ 生成。
    assert_eq!(
        m.de_variant_list(&words(&["认真", "的", "思考"])),
        vec![(1, "地")]
    );
    // 现有读法已是最优：不生成。
    assert!(m
        .de_variant_list(&words(&["认真", "地", "思考"]))
        .is_empty());
    // 的 → 得（+12）。
    assert_eq!(
        m.de_variant_list(&words(&["滚", "的", "快"])),
        vec![(1, "得")]
    );
    assert!(m.de_variant_list(&words(&["滚", "得", "快"])).is_empty());
    // 门槛：(累, 人) 的 5 / 地 6 只高出 1 分 → 不足以生成。
    assert!(m.de_variant_list(&words(&["累", "的", "人"])).is_empty());
    // 句末的 的/地/得（无后词）与词内末字不在单字变体范围内。
    assert!(m.de_variant_list(&words(&["滚", "得"])).is_empty());
    // 多处同错：每处各报一个。
    let both = m.de_variant_list(&words(&["滚", "的", "快", "认真", "的", "思考"]));
    assert_eq!(both, vec![(1, "得"), (4, "地")]);

    // 老库回退：词级表为空时走 di_variant_index（只做 的→地）。
    m.clear_de_ctx_for_test();
    assert_eq!(
        m.de_variant_list(&words(&["认真", "的", "思考"])),
        vec![(1, "地")]
    );
    // 老模型不生成 的→得（这正是「利息滚的快」修不上的原因）。
    assert!(m.de_variant_list(&words(&["滚", "的", "快"])).is_empty());
}

#[test]
fn test_path_delta_symmetric_and_word_final_word_specific() {
    let mut m = model();
    // 单字槽：原始读法与替换后的读法各自经 path_delta 取分，差值 = 槽位分差。
    assert_eq!(m.path_delta(&words(&["滚", "的", "快"])), 0);
    assert_eq!(m.path_delta(&words(&["滚", "得", "快"])), 12);
    // 词内末字（干的 → 干得）：两词路径也计分，同一函数、同一个差。
    assert_eq!(m.path_delta(&words(&["干的", "漂亮"])), 0);
    assert_eq!(m.path_delta(&words(&["干得", "漂亮"])), 12);
    // 词内末字只用 (词头, 后词) 的词专属证据：没有词对/词类行就不动——
    // 「觉得 + 很好」不会被 (v, 很) 的类级行改坏。
    assert_eq!(m.path_delta(&words(&["觉得", "很好"])), 0);
    assert_eq!(m.path_delta(&words(&["笑得", "很"])), 0);
    // 对照：同样的 (v, 很) 类级证据对**单字**槽生效。
    assert_eq!(m.path_delta(&words(&["笑", "得", "很"])), 12);
    assert_eq!(m.path_delta(&words(&["笑", "的", "很"])), 0);

    // 词内末字变体：增益 ≥ 门槛才生成，返回的 bonus 恒 0（分数在 path_delta 里）。
    assert_eq!(
        m.de_word_variant("干的", "<s>", "漂亮"),
        Some(("干得".to_string(), 0))
    );
    assert_eq!(m.de_word_variant("干得", "<s>", "漂亮"), None);
    assert_eq!(m.de_word_variant("觉得", "我", "很好"), None);
    assert_eq!(m.de_word_variant("笑得", "他", "很"), None);

    // 老库回退：lift 路径——词内末字走 lift + bonus（把增益叠给变体）。
    m.clear_de_ctx_for_test();
    let (text, bonus) = m
        .de_word_variant("干的", "<s>", "漂亮")
        .expect("lift 路径应生成");
    assert_eq!(text, "干得");
    assert!(bonus > 0, "老模型的 bonus 是增益本身");
}

/// 搭配证据按 de 音节读法共享（让位/模板证据门用）。用种子副本：真词对的
/// bigram 计数只有种子里有。
#[test]
fn test_pair_evidence_shared_across_de_readings() {
    let db = crate::engine::tests_query::seed_copy("de_pair_evidence");
    let mut engine = crate::engine::Engine::new_with_db(&db).expect("seed db");
    // 前置：种子里 的|活动 有搭配、地|活动 没有。
    let direct = engine.freq.word_bigram_count("地", "活动");
    let sibling = engine.freq.word_bigram_count("的", "活动");
    assert!(
        sibling > direct,
        "前置：的|活动 应多于 地|活动（{sibling} vs {direct}）"
    );
    // 词级模型可用：地|活动 拿到兄弟读法的证据（于是让位状态与 的|活动 一致）。
    assert_eq!(engine.pair_evidence("地", "活动"), sibling);
    assert_eq!(engine.pair_evidence("的", "活动"), sibling);
    // 「德」是同一音节的非助词读法，一并共享。
    assert_eq!(engine.pair_evidence("德", "活动"), sibling);
    // 老库回退：只认直接计数。
    engine.grammar.clear_de_ctx_for_test();
    assert_eq!(engine.pair_evidence("地", "活动"), direct);
    crate::engine::tests_query::seed_copy_cleanup(&db);
}
