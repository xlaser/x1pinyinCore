//! Engine 测试 · 量词→名词选择表 DP 先验。
//!
//! 机制：`lm_prior_score` P2 双 miss 第三级回退多查一份证据——prev 经
//! `clsel_key` 归一到量词（一件/两件/这件/裸「件」→「件」），再以
//! `clsel:` 命名空间键查 `x1colloc` 里的 (clsel:量词, 名词, count) 行，
//! 伪计数与口语动宾同公式。量词是同音重灾区（一件衣服→意见衣服、
//! 一间教室→意见教室），正确量词由其后名词决定；种子里这类证据几乎为空。
//!
//! 守护六点：
//! 1. 归一函数只认形态（前缀 1–3 字 + 单字，或裸单字），数词/指示词不归一；
//! 2. 入库键与查询键一致（`colloc_key_ns` == `colloc_key("clsel:件", ..)`）；
//! 3. 默认开（冷启动验证通过后的生产态；`X1_CLSEL=0` 逃生口）；
//! 4. 双 miss 锚点精确拿到公式分，不同数词/指示词共享同一份证据；
//!    非数量词 prev 与无证据对开关零差异；与口语动宾通道键空间隔离
//!    （关归一开关后数据完全不可见）；
//! 5. 裸量词框架守卫：只在「数量字 | 量词 | 名词」或「单字动词 | 量词 | 名词」
//!    逐字切分时生效，「停车|位|吗」「分享|只|腿」这类名词/副词残片不算量词
//!    （实测回归）；
//! 6. 种子数据端到端：日常数量名冷启动翻转，关掉开关逐字回到旧输出。
//!
//! 副本一律走 seed_copy（绝不直接开仓库种子）。

use super::*;
use crate::grammar::{colloc_key, colloc_key_ns};
use crate::lm::{
    clsel_key, clsel_quantity_prefix, interpolated_logp, map_lm_score, oral_vo_pseudo_count,
    CLSEL_NS, COLLOCATION_TOTAL_FLOOR, TOTAL_FREQ,
};

/// 向副本注入锚点证据（幂等；防种子漂移导致前置条件失效）。
/// `prev` 传完整入库键（含 `clsel:` 命名空间）。
fn inject_colloc(db: &str, prev: &str, curr: &str, count: u32) {
    let conn = rusqlite::Connection::open(db).expect("open seed copy");
    conn.execute(
        "INSERT OR REPLACE INTO x1colloc(prev,curr,count) VALUES (?1,?2,?3)",
        rusqlite::params![prev, curr, count],
    )
    .expect("inject colloc");
}

/// 伪计数公式分（ctx 两词以内、trigram 无命中的双 miss 转移）。
/// 返回 (关闭态 = unigram 基线, 开启态)。
fn expected_scores(freq: u32, count: u32) -> (i32, i32) {
    let p1 = (freq as f64 + 1.0) / (TOTAL_FREQ + 1.0);
    (
        map_lm_score(interpolated_logp(p1, 0.0, 0.0)),
        map_lm_score(interpolated_logp(
            p1,
            oral_vo_pseudo_count(count) as f64 / COLLOCATION_TOTAL_FLOOR as f64,
            0.0,
        )),
    )
}

/// 双 miss 前置断言：种子 bigram / 词库组合词 / 真词键口语行全部无证据。
fn assert_double_miss(engine: &Engine, prev: &str, text: &str) {
    assert_eq!(
        engine.freq.seed_bigram_count_and_total(prev, text).0,
        0,
        "前置：{prev}→{text} 种子 bigram 必须 miss"
    );
    assert!(
        engine.dict.collocation_freq(prev, text, "").is_none(),
        "前置：{prev}{text} 不是词库组合词"
    );
    assert_eq!(engine.freq.user_word_bigram_count(prev, text), 0);
    assert_eq!(
        engine.grammar.colloc_count(prev, text),
        0,
        "前置：{prev}→{text} 不得有真词键的口语搭配行（命名空间隔离的前提）"
    );
}

fn ctx2(a: &str, b: &str) -> Vec<String> {
    vec![a.to_string(), b.to_string()]
}

#[test]
fn test_clsel_key_normalization() {
    // 数词 / 指示 / 疑问 / 每 / 几 / 半 / 序数 / 约量：都归一到量词本身。
    for (prev, key) in [
        ("一件", "件"),
        ("两件", "件"),
        ("三件", "件"),
        ("这件", "件"),
        ("那件", "件"),
        ("哪件", "件"),
        ("每件", "件"),
        ("几件", "件"),
        ("半件", "件"),
        ("两百件", "件"),
        ("第一个", "个"),
        ("各种", "种"),
        ("多位", "位"),
        ("数名", "名"),
        ("整套", "套"),
    ] {
        assert_eq!(clsel_key(prev), Some(key), "归一失败：{prev}");
    }
    // 裸单字：非前缀字即候选量词（DP 把 一|件|衣服 逐字切分时的「件」；
    // 是否真是量词由框架守卫裁定）。
    assert_eq!(clsel_key("件"), Some("件"));
    assert_eq!(clsel_key("粒"), Some("粒"));
    // 前缀字本身不是量词：裸数词/指示词、纯数词。
    assert_eq!(clsel_key("一"), None);
    assert_eq!(clsel_key("这"), None);
    assert_eq!(clsel_key(""), None);
    assert_eq!(clsel_key("一二"), None);
    assert_eq!(clsel_key("三百"), None);
    // 非前缀开头：意见（「见」前是「意」）。
    assert_eq!(clsel_key("意见"), None);
    // 前缀超过 3 字不归一（罕见且无证据可查）。
    assert_eq!(clsel_key("二百三十四件"), None);
    // 形态命中但末字不是量词也返回键——是否真量词由表里有无 clsel:X 的行决定。
    assert_eq!(clsel_key("一直"), Some("直"));
    assert_eq!(clsel_key("多元"), Some("元"));

    // 框架守卫的判据：1–3 个纯数量字。
    for w in ["一", "两", "这", "几", "二十", "三百"] {
        assert!(clsel_quantity_prefix(w), "{w} 应是数量词成分");
    }
    for w in ["", "一二三四", "停车", "分享", "一辆", "半件"] {
        assert!(!clsel_quantity_prefix(w), "{w} 不应是数量词成分");
    }
}

#[test]
fn test_clsel_key_namespace_matches_loader() {
    // 入库侧（写 prev="clsel:件"）经 loader 的 colloc_key 入表；
    // 查询侧用 colloc_count_ns 的 colloc_key_ns。两者必须逐位相等，否则查不到。
    for (cl, noun) in [("件", "衣服"), ("粒", "米"), ("名", "学生")] {
        let stored = format!("{CLSEL_NS}{cl}");
        assert_eq!(
            colloc_key_ns(CLSEL_NS, cl, noun),
            colloc_key(&stored, noun),
            "入库键/查询键漂移：{cl}→{noun}"
        );
    }
    // 命名空间行与真实词键隔离：裸量词「件」的键 ≠ 表里的键。
    assert_ne!(
        colloc_key_ns(CLSEL_NS, "件", "衣服"),
        colloc_key("件", "衣服")
    );
}

#[test]
fn test_clsel_default_on() {
    let db = super::tests_query::seed_copy("clsel_default");
    let engine = Engine::new_with_db(&db).expect("seed db");
    assert!(
        engine.clsel_enabled(),
        "默认开（冷启动验证通过后翻默认；X1_CLSEL=0 逃生口）"
    );
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_clsel_hook_shares_evidence_across_numerals() {
    let db = super::tests_query::seed_copy("clsel_hit");
    // grammar 在 new_with_db 时加载 x1colloc——注入必须先于引擎构造。
    // 计数 17 高于语料层（粒→米 语料层无证据），保证锚点走注入值。
    inject_colloc(&db, "clsel:粒", "米", 17);
    let engine = Engine::new_with_db(&db).expect("seed db");

    for prev in ["一粒", "两粒", "这粒", "几粒", "粒"] {
        assert_double_miss(&engine, prev, "米");
    }
    // ctx 两词时 trigram 不得命中（否则 p3≠0，公式分不成立）。
    assert_eq!(engine.trigram_count_with_seed("一", "粒", "米"), 0);

    let freq = engine.dict.freq_for_text("米").expect("米 在词库");
    let (expected_off, expected_on) = expected_scores(freq, 17);

    engine.set_oral_vo_enabled(false);
    engine.set_clsel_enabled(false);
    // 数量词（归一通道，不看 prev2）与裸「粒」（框架守卫通过：prev2=一）
    // 共享同一份证据。
    let cases = [
        vec!["一粒".to_string()],
        vec!["两粒".to_string()],
        vec!["这粒".to_string()],
        vec!["几粒".to_string()],
        ctx2("一", "粒"),
        ctx2("二十", "粒"),
    ];
    for ctx in &cases {
        let s_off = engine.lm_prior_score(ctx, "米", freq);
        engine.set_clsel_enabled(true);
        let s_on = engine.lm_prior_score(ctx, "米", freq);
        engine.set_clsel_enabled(false);
        let label = ctx.join("|");
        assert_eq!(s_off, expected_off, "{label}：关闭态必须等于 unigram 基线");
        assert_eq!(s_on, expected_on, "{label}：开启态必须精确等于伪计数公式分");
    }

    // 裸量词框架守卫：裸字只在两种框架里算量词——①「数量字 + 量词」；
    // ②「单字动词 + 量词」（买瓶水/喝杯茶：口语省「一」的 V+量+N，要求单音节
    // 动词）。拦截形态来自实测回归（停车位吗→停车位马 / 只推用过的→只腿用过的）。
    let db2 = super::tests_query::seed_copy("clsel_guard");
    inject_colloc(&db2, "clsel:只", "腿", 17);
    inject_colloc(&db2, "clsel:位", "马", 17);
    inject_colloc(&db2, "clsel:瓶", "水", 17);
    let engine2 = Engine::new_with_db(&db2).expect("seed db");
    engine2.set_oral_vo_enabled(false);
    let freq_tui = engine2.dict.freq_for_text("腿").expect("腿 在词库");
    let freq_ma = engine2.dict.freq_for_text("马").expect("马 在词库");
    let freq_shui = engine2.dict.freq_for_text("水").expect("水 在词库");
    assert_double_miss(&engine2, "只", "腿");
    assert_double_miss(&engine2, "位", "马");
    assert_double_miss(&engine2, "瓶", "水");
    assert_eq!(engine2.trigram_count_with_seed("一", "只", "腿"), 0);
    assert_eq!(engine2.trigram_count_with_seed("一", "位", "马"), 0);
    assert_eq!(engine2.trigram_count_with_seed("买", "瓶", "水"), 0);
    // 前置：买 是词库单字动词，停车/分享 不是单字。
    assert!(engine2.grammar.is_mono_verb("买"));
    assert!(!engine2.grammar.is_mono_verb("停车"));
    assert!(!engine2.grammar.is_mono_verb("分享"));
    let (tui_off, tui_on) = expected_scores(freq_tui, 17);
    let (ma_off, ma_on) = expected_scores(freq_ma, 17);
    let (shui_off, shui_on) = expected_scores(freq_shui, 17);
    engine2.set_clsel_enabled(true);
    // 副词「只」+ 名词（prev2=双音节动词）：守卫拦下。
    let guarded = engine2.lm_prior_score(&ctx2("分享", "只"), "腿", freq_tui);
    assert_eq!(
        guarded, tui_off,
        "分享|只|腿：「只」是副词，不得吃到量词证据"
    );
    // 名词残片「位」（prev2=停车）：守卫拦下。
    let guarded2 = engine2.lm_prior_score(&ctx2("停车", "位"), "马", freq_ma);
    assert_eq!(
        guarded2, ma_off,
        "停车|位|马：「位」是名词残片，不得吃到量词证据"
    );
    // 双音节动词后的裸字（非单音节 V+量+N 框架）：保守不算。
    let guarded3 = engine2.lm_prior_score(&ctx2("购买", "瓶"), "水", freq_shui);
    assert_eq!(
        guarded3, shui_off,
        "购买|瓶|水：双音节动词不构成省「一」框架"
    );
    // 真·逐字切分（一|只|腿 / 一|位|马 / 买|瓶|水）：守卫放行，同公式分。
    assert_eq!(
        engine2.lm_prior_score(&ctx2("一", "只"), "腿", freq_tui),
        tui_on
    );
    assert_eq!(
        engine2.lm_prior_score(&ctx2("一", "位"), "马", freq_ma),
        ma_on
    );
    assert_eq!(
        engine2.lm_prior_score(&ctx2("买", "瓶"), "水", freq_shui),
        shui_on
    );
    // 句首裸量词（ctx 只有一词，无 prev2 可判）：保守不算。
    assert_eq!(
        engine2.lm_prior_score(&["只".to_string()], "腿", freq_tui),
        tui_off
    );
    super::tests_query::seed_copy_cleanup(&db2);

    // 非量词 prev：开关零差异（归一只认数量词/裸单字形态，查不到行即 0）。
    let ctx = vec!["医理".to_string()];
    let a = engine.lm_prior_score(&ctx, "米", freq);
    engine.set_clsel_enabled(true);
    let b = engine.lm_prior_score(&ctx, "米", freq);
    engine.set_clsel_enabled(false);
    assert_eq!(a, b, "非数量词 prev 不得吃到量词证据");

    // 键空间隔离：只开口语动宾通道时，表里的行完全不可见——
    // X1_CLSEL=0 即完全关断（数据不会从别的通道漏出来）。
    engine.set_oral_vo_enabled(true);
    let oral_only = engine.lm_prior_score(&ctx2("一", "粒"), "米", freq);
    assert_eq!(
        oral_only, expected_off,
        "口语动宾通道不得查到 clsel: 命名空间行"
    );
    engine.set_oral_vo_enabled(false);

    // 无证据对：开关零差异（表里没有的量词/名词不补分）。
    assert_double_miss(&engine, "一件", "桌");
    assert_eq!(
        engine.grammar.colloc_count_ns(CLSEL_NS, "件", "桌"),
        0,
        "前置：件→桌 不在表里"
    );
    let freq_zhuo = engine.dict.freq_for_text("桌").expect("桌 在词库");
    let ctx_jian = vec!["一件".to_string()];
    let miss_off = engine.lm_prior_score(&ctx_jian, "桌", freq_zhuo);
    engine.set_clsel_enabled(true);
    let miss_on = engine.lm_prior_score(&ctx_jian, "桌", freq_zhuo);
    engine.set_clsel_enabled(false);
    assert_eq!(miss_off, miss_on, "无搭配实据的 miss 不得补分");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_clsel_generic_classifier_flattened_in_seed() {
    // 数据守护：通用量词「个」的行计数必须拉平到整理层档位（3）。
    // 个 不选择名词，语料计数只反映名词自身频率（个月 1526 / 个人 986）；
    // 拉平防的是把语料域偏差当搭配强度——实测「那|个|月」的强证据会把
    // 「那个月」拆碎带偏后文（那个月挺过来了→听过来了）。入库口径在
    // CLSEL_GENERIC；本测试防重跑脚本时口径漂移。
    let db = super::tests_query::seed_copy("clsel_generic");
    let engine = Engine::new_with_db(&db).expect("seed db");
    for noun in ["月", "人", "生命", "问题"] {
        let c = engine.grammar.colloc_count_ns(CLSEL_NS, "个", noun);
        assert_eq!(c, 3, "通用量词 个→{noun} 计数必须拉平为 3（实得 {c}）");
    }
    // 对照：专属量词保留语料强弱（件→衣服 39 / 件→事 都是高计数行）。
    assert!(
        engine.grammar.colloc_count_ns(CLSEL_NS, "件", "衣服") > 3,
        "专属量词应保留语料计数强弱"
    );
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_clsel_cold_start_end_to_end() {
    // 种子数据端到端（表已并入种子）：日常数量名冷启动翻转。
    // 每例断言「开 = 期望句」且「关 = 旧输出」——锁定的是本机制的效果与可逆性。
    // 报数口径（既定规则）：合理歧义不算错。这里的「期望句」
    // 是语料原句，不是唯一正确句——如 dagewenhao 的「大哥问好」同样语法成立，
    // 断言它只用于钉住机制行为，不得据此把该读法当错误（更不得为它加机制）。
    let db = super::tests_query::seed_copy("clsel_e2e");
    let engine = Engine::new_with_db(&db).expect("seed db");
    // 隔离本机制自身的效果：句末语气词加分同样默认开，且会改变部分句子在
    // 「量词表关闭」态的首选（zanmenjiangemianba：关闭态最优前缀是 贱格|面，
    // 句末语气词加分让 吧 直接在该前缀上胜出）。本测试的「旧输出」记录于该机制之前。
    engine.set_sfp_enabled(false);
    let cases = [
        // 数量词读法归一（prev = 一件/一杯/一只…）
        ("yijiandayi", "一件大衣", "意见大衣"),
        ("yijianchenshan", "一件衬衫", "意见衬衫"),
        ("yijianliwu", "一件礼物", "意见礼物"),
        ("yibeijiu", "一杯酒", "一杯酒"), // 语料增量：bigram 证据已足以直出
        ("yizhiniao", "一只鸟", "一直溺"),
        ("yidingmaozi", "一顶帽子", "一定毛子"),
        ("yiduoyun", "一朵云", "一多云"),
        ("yidingzhangpeng", "一顶帐篷", "一定帐篷"),
        // 裸量词框架②：单字动词 + 量词（DP 逐字切分 喝|杯|茶 / 见|个|面 / 打|个|问号）
        ("chulaihebeichaba", "出来喝杯茶吧", "出来喝被查吧"),
        ("zanmenjiangemianba", "咱们见个面吧", "咱们间隔面吧"),
        ("dagewenhao", "打个问号", "大哥问好"),
    ];
    for (input, want, off_expect) in cases {
        engine.set_clsel_enabled(true);
        let top_on = engine
            .process(input)
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        engine.set_clsel_enabled(false);
        let top_off = engine
            .process(input)
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        engine.set_clsel_enabled(true);
        assert_eq!(
            top_on, want,
            "{input}：开启态首选应为期望句（非唯一正确句）"
        );
        assert_eq!(top_off, off_expect, "{input}：关闭态应逐字回到旧输出");
    }
    super::tests_query::seed_copy_cleanup(&db);
}
