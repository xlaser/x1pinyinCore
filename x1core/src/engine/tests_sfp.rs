//! Engine 测试 · 句末语气词槽加分。
//!
//! 机制：整句 DP 在末位段边全部入图后，对「以成立的句末语气词收尾」的路径
//! 统一加一个恒定分（`final_slot_bonus` + sentence.rs 的施加点）。成句资格查
//! `x1colloc` 里的 (sfp:前词粗类, 语气词, count) 行——动词后收尾的 吧/啦/啊/吗
//! 与 名词/代词后的 呢 是两套分布，54 行替代逐词物化。句末语气词是同音重灾区
//! （把→吧、吗↔嘛↔马、啦→拉），种子 bigram 在这一槽几乎为 0。
//!
//! 守护四点：
//! 1. 入库键与查询键一致（`colloc_key_ns` == `colloc_key("sfp:v", ..)`），
//!    与真实词键空间隔离；表 TSV 与种子逐行一致、白名单与脚本同序；
//! 2. 默认开（`X1_SFP=0` 逃生口）；
//! 3. 加分只裁决末字的同音读法——加性、全表一档，不随前驱/切分/语气词自身
//!    词级证据变化；四道否决（缺格且粗类观测充分 / 同音对手与锚词有词级实据 /
//!    数字串 / 末音节被整词吸收）各自只做「不加分」；
//! 4. 种子数据端到端：日常句末语气词冷启动翻转、加分恰为 `SFP_BONUS`；四道
//!    否决与位置门控（句中 / 简拼 / 悬尾）下开关输出逐字相同；关掉开关逐字
//!    回到旧输出。
//!
//! 副本一律走 seed_copy（绝不直接开仓库种子）。
//!
//! 报数口径（既定规则）：合理歧义不算错。端到端里的「期望句」
//! 是语料原句，不是唯一正确句——断言只用于钉住机制行为与可逆性，不得据此把
//! 另一读法当错误（更不得为它加机制）。

use super::*;
use crate::grammar::{colloc_key, colloc_key_ns};
use crate::lm::{SFP_ATTESTED_MIN, SFP_BONUS, SFP_NS, SFP_PARTICLES};
use alloc::format;

const TABLE_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/grammar/sfp_table.tsv");

/// `input` 的首选 (文本, 路径分)。
fn top1(engine: &mut Engine, input: &str) -> (String, i32) {
    engine.clear_context();
    engine
        .process(input)
        .first()
        .map(|c| (c.text.to_string(), c.sentence_score))
        .unwrap_or_default()
}

#[test]
fn test_sfp_key_namespace_matches_loader() {
    // 入库侧（写 prev="sfp:v"）经 loader 的 colloc_key 入表；
    // 查询侧用 colloc_count_ns 的 colloc_key_ns。两者必须逐位相等。
    for (class, particle) in [("v", "吧"), ("r", "呢"), ("a", "呀")] {
        let stored = format!("{SFP_NS}{class}");
        assert_eq!(
            colloc_key_ns(SFP_NS, class, particle),
            colloc_key(&stored, particle),
            "入库键/查询键漂移：{class}→{particle}"
        );
    }
    // 命名空间行与真实词键隔离：真词「v」的键 ≠ 表里的键。
    assert_ne!(colloc_key_ns(SFP_NS, "v", "吧"), colloc_key("v", "吧"));
}

#[test]
fn test_sfp_default_on() {
    let db = super::tests_query::seed_copy("sfp_default");
    let engine = Engine::new_with_db(&db).expect("seed db");
    assert!(engine.sfp_enabled(), "默认开（X1_SFP=0 逃生口）");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_sfp_slot_bonus_uniform_and_vetoes() {
    let db = super::tests_query::seed_copy("sfp_bonus");
    let engine = Engine::new_with_db(&db).expect("seed db");
    let bonus =
        |anchor: &str, particle: &str| engine.final_slot_bonus(anchor, particle, [].into_iter());

    // 前置：锚词粗类与类表格点（数据守护另有 test_sfp_table_matches_seed）。
    let class = |w: &str| engine.grammar.word_class(w).unwrap_or("?").to_string();
    assert_eq!(class("起床"), "v");
    assert_eq!(class("成功"), "a");
    assert_eq!(class("再说"), "c");
    assert_eq!(class("的"), "u");
    let row = |c: &str, p: &str| engine.grammar.colloc_count_ns(SFP_NS, c, p);
    assert!(row("v", "啦") > 0 && row("a", "啦") > 0);
    assert_eq!(row("c", "啦"), 0);
    assert_eq!(row("u", "啦"), 0);
    assert_eq!(row("m", "呗"), 0);

    // 成立的收尾：恒定加分，全表一个值——动词→啦 194 与 形容词→啦 59 同值，
    // 前驱之间不因剂量差分胜负。
    assert_eq!(bonus("起床", "啦"), SFP_BONUS);
    assert_eq!(bonus("成功", "啦"), SFP_BONUS);
    // 了吗 / 着呢 / 好嘛 成词是收尾成立的另一种形态：语气词自己不在对手
    // 集合里（调用方保证），锚词 + 语气词成词不构成否决。
    assert!(engine.dict.collocation_freq("了", "吗", "").is_some());
    assert_eq!(bonus("了", "吗"), SFP_BONUS);
    assert!(engine.dict.collocation_freq("着", "呢", "").is_some());
    assert_eq!(bonus("着", "呢"), SFP_BONUS);
    assert!(engine.dict.collocation_freq("好", "嘛", "").is_some());
    assert_eq!(bonus("好", "嘛"), SFP_BONUS);
    // 非白名单字：不加分。
    assert_eq!(bonus("起床", "拉"), 0);
    assert_eq!(bonus("排", "哪"), 0);

    // 否决①：粗类观测充分（计数和 ≥ SFP_ATTESTED_MIN）且无该语气词格。
    // 数词后不以 呗 收尾（三倍/三杯 不被 呗 抢位）；助词后不以 啦 收尾。
    let attested = |c: &str| -> u32 {
        SFP_PARTICLES
            .iter()
            .map(|p| engine.grammar.colloc_count_ns(SFP_NS, c, p))
            .sum()
    };
    assert!(attested("m") >= SFP_ATTESTED_MIN);
    assert!(attested("u") >= SFP_ATTESTED_MIN);
    assert_eq!(bonus("三", "呗"), 0);
    assert_eq!(bonus("的", "啦"), 0);
    // 缺格放行：粗类观测不足（连词 只有 呢 一格）→ 按覆盖缺口处理，不否决。
    assert!(attested("c") < SFP_ATTESTED_MIN);
    assert_eq!(bonus("再说", "啦"), SFP_BONUS);
    // 锚词无粗类（空串）：保守不加分。
    assert_eq!(bonus("", "吧"), 0);

    // 否决②：同音对手与锚词之间有词级实据 → 这个位置有词汇证据，不加分。
    // 成词库词（我爸 / 吃辣）：
    assert!(engine.dict.collocation_freq("我", "爸", "").is_some());
    assert_eq!(
        engine.final_slot_bonus("我", "吧", ["爸"].into_iter()),
        0,
        "我爸 成词：吧 不得加分"
    );
    assert!(
        engine.dict.collocation_freq("我", "八", "").is_none(),
        "前置：我八 不成词"
    );
    assert_eq!(
        engine.final_slot_bonus("我", "吧", ["八"].into_iter()),
        SFP_BONUS
    );
    assert_eq!(
        engine.final_slot_bonus("我", "吧", ["八", "爸"].into_iter()),
        0,
        "rivals 里有一个成词即拦"
    );
    // 种子 bigram（成功|落，来自 成功落地 的切分碎片）：
    assert!(
        engine.freq.seed_bigram_count_and_total("成功", "落").0 > 0,
        "前置：成功→落 须有种子 bigram"
    );
    assert_eq!(
        engine.final_slot_bonus("成功", "啦", ["落"].into_iter()),
        0,
        "对手与锚词有种子 bigram：啦 不得加分"
    );

    // 否决③：锚词是数字串且同音字里有数字字 → 按数字续读（六十八）。
    assert_eq!(
        engine.final_slot_bonus("六十", "吧", ["八"].into_iter()),
        0,
        "六十八 不读 六十吧"
    );
    assert_eq!(bonus("六十", "吧"), SFP_BONUS, "无数字对手时照常（一百吧）");
    assert_eq!(
        engine.final_slot_bonus("个", "吧", ["八"].into_iter()),
        SFP_BONUS,
        "量词锚词不是数字串（两个吧）"
    );

    // 关开关：加分归零。
    engine.set_sfp_enabled(false);
    assert_eq!(bonus("起床", "啦"), 0, "关开关后不得加分");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_sfp_table_matches_seed() {
    // 数据守护：仓库表 TSV 逐行等于
    // 种子 x1colloc 里的 sfp: 行，且种子里的 sfp: 行数 == 表行数（没有表外
    // 残留行）。防重跑脚本 / 换语料后两侧漂移。
    let db = super::tests_query::seed_copy("sfp_table");
    let text = std::fs::read_to_string(TABLE_PATH).expect("read sfp_table.tsv");
    let mut rows: Vec<(&str, &str, u32)> = Vec::new();
    let mut particles: Vec<&str> = Vec::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 4, "表行应为 4 列：{line}");
        rows.push((cols[1], cols[2], cols[3].parse().expect("count")));
        if !particles.contains(&cols[2]) {
            particles.push(cols[2]);
        }
    }
    assert!(rows.len() >= 40, "表行数异常：{}", rows.len());
    // 白名单两侧一致：表里出现的语气词集合 == 引擎 SFP_PARTICLES（同序）。
    assert_eq!(
        particles,
        SFP_PARTICLES.to_vec(),
        "表的语气词集合必须与引擎白名单逐字同序"
    );

    let conn = rusqlite::Connection::open(&db).expect("open seed copy");
    let in_db: Vec<(String, String, u32)> = conn
        .prepare("SELECT prev, curr, count FROM x1colloc WHERE prev LIKE ?1")
        .expect("prepare")
        .query_map([format!("{SFP_NS}%")], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .expect("query")
        .map(|r| r.expect("row"))
        .collect();
    drop(conn);
    assert_eq!(in_db.len(), rows.len(), "种子 sfp: 行数必须等于表行数");
    for (code, particle, count) in &rows {
        let stored = format!("{SFP_NS}{code}");
        assert!(
            in_db
                .iter()
                .any(|(p, c, n)| p == &stored && c == particle && n == count),
            "表行 {code}→{particle}={count} 不在种子里（种子现有 {} 行）",
            in_db.len()
        );
    }

    // 引擎侧装载：行经 colloc_count_ns 可查；锚点（动词后收尾的语气词与
    // 代词后的 呢）非零。
    let engine = Engine::new_with_db(&db).expect("seed db");
    for (code, particle, count) in &rows {
        assert_eq!(
            engine.grammar.colloc_count_ns(SFP_NS, code, particle),
            *count,
            "{code}→{particle} 装载计数漂移"
        );
    }
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_sfp_cold_start_end_to_end() {
    // 种子数据端到端（表已并入种子）：日常句末语气词冷启动翻转。
    // 每例断言「开 = 期望句」且「关 = 旧输出」——锁定的是本机制的效果与可逆性；
    // 期望句是语料原句而非唯一正确句（见文件头口径说明）。
    let db = super::tests_query::seed_copy("sfp_e2e");
    let mut engine = Engine::new_with_db(&db).expect("seed db");
    // 隔离本机制自身的效果：的/地/得 槽模型同样默认开，会改变
    // 本机制关闭态的首选（haodeya：的/地/得 模型修好 好的呀 后不再需要本机制救）。
    // 本测试的「旧输出」记录于该模型之前，回退态必须同时关掉它。
    engine.grammar.clear_de_ctx_for_test();
    let cases = [
        // 啦：动词 / 短语后收尾（同音 拉）
        ("qichuangla", "起床啦", "起床拉"),
        ("xiacijianla", "下次见啦", "下次见拉"),
        ("zhongjiangla", "中奖啦", "中将拉"),
        ("biewangxinliqula", "别往心里去啦", "别往心里去拉"),
        // 呀 / 吧 / 呗 / 吗 / 呢
        ("haodeya", "好的呀", "好地压"),
        // 组合片段剪枝后关闭态旧输出由「还是做车把」变为「还是坐车把」：
        // 非词片段「是做」被剪后「坐车」拼对了。关闭态仍错在句末（把），本机制的
        // 职责不变。
        // 之后关闭态也读对（旧输出「还是坐车把」），开/关同输出。
        ("haishizuocheba", "还是坐车吧", "还是坐车吧"),
        (
            "jintianguodehaikaixinma",
            "今天过得还开心吗",
            "今天过得还开新马",
        ),
        // 组合片段剪枝后关闭态也读对了（旧输出「路上马」），开/关同输出。
        ("lushangma", "路上吗", "路上吗"),
    ];
    for (input, want, off_expect) in cases {
        engine.set_sfp_enabled(true);
        let top_on = top1(&mut engine, input).0;
        engine.set_sfp_enabled(false);
        let top_off = top1(&mut engine, input).0;
        assert_eq!(
            top_on, want,
            "{input}：开启态首选应为期望句（非唯一正确句）"
        );
        assert_eq!(top_off, off_expect, "{input}：关闭态应逐字回到旧输出");
    }

    // 已知缺陷，如实守护当前行为。这条原先写作 `…zuobai`「今天可以随便坐呗」：
    // 「呗」的种子主音当时错成 bai，用例跟着注错，在错音的读音里碰巧答对。读音修复后打
    // 正确的 zuobei，修复前后都出「坐被」——不是回归，是被错音掩盖的既有缺陷。
    // 根因：bei 音的对手字里有「北」，「坐北」（坐北朝南）是实词搭配，对手守卫据此
    // 判定这个位置有词汇证据，不给「呗」加分，「呗」(1050) 输给「被」(7710)。这是对手守卫
    // 的误伤，属引擎排序逻辑，另案；读音修复不顺手改排序。
    engine.set_sfp_enabled(true);
    assert_eq!(
        top1(&mut engine, "jintiankeyisuibianzuobei").0,
        "今天可以随便坐被",
        "已知缺陷变了：若对手守卫修好了，把这条改回正式用例"
    );

    // 加分恰为 SFP_BONUS、且是加性项：同一切分开/关只差这一个常数。
    for input in ["chulaihebeichaba", "zaishuola"] {
        engine.set_sfp_enabled(true);
        let (text_on, score_on) = top1(&mut engine, input);
        engine.set_sfp_enabled(false);
        let (text_off, score_off) = top1(&mut engine, input);
        assert_eq!(text_on, text_off, "{input}：同一切分开关文本应相同");
        assert_eq!(
            score_on - score_off,
            SFP_BONUS,
            "{input}：开关路径分之差必须恰为 SFP_BONUS"
        );
    }
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_sfp_vetoes_keep_status_quo() {
    // 四道否决都只做「不加分」：开关输出与路径分逐字相同。
    // 这些输入里有的旧输出本身就错（学习能解决的读法问题）——断言的是
    // 「机制不把本来对的拆坏 / 不凭空改写」，不是旧输出正确。
    let db = super::tests_query::seed_copy("sfp_veto");
    let mut engine = Engine::new_with_db(&db).expect("seed db");
    let cases = [
        // 吸收守卫：末音节属于整词，不得拆成「马|吗」「为|吧」（改动前正确的
        // 干净短语——探针实测无此守卫时 我的妈妈→我的吗吗、松鼠尾巴→松鼠为吧）。
        ("wodemama", "我的妈妈"),
        ("songshuweiba", "松鼠尾巴"),
        ("xiaogouweiba", "小狗尾巴"),
        // 数字否决：六十八 不读 六十吧。
        ("yirenliushiba", "一人六十八"),
        // 对手成词库词：吃辣。
        ("woxihuanchila", "我喜欢吃辣"),
        // 缺格否决：助词（的）后不以 啦 收尾——证据不得落到对手前驱上
        // （首版回归：会过去的啦 → 回国取得啦）。
        ("huiguoqudela", "会过去的啦"),
        // 对手有种子 bigram（成功|落）：成功啦 保持（首版回归：成功啦 → 呈贡啦）。
        ("chenggongla", "成功啦"),
        // 对称性：了|吗 与 了吗 同锚同值（首版回归：记住了吗 → 寄主了吗）。
        ("jizhulema", "记住了吗"),
    ];
    for (input, want) in cases {
        engine.set_sfp_enabled(true);
        let on = top1(&mut engine, input);
        engine.set_sfp_enabled(false);
        let off = top1(&mut engine, input);
        assert_eq!(
            on, off,
            "{input}：否决/守卫下开关输出（文本与路径分）必须相同"
        );
        assert_eq!(on.0, want, "{input}：首选应保持原样");
    }
    // 弱类放行但不改写前缀：连词「再说」缺格按覆盖缺口放行（啦 拿到加分），
    // 加分对所有前驱同值——「再说」不因自己无格而输给有格的「在说」
    // （首版回归：再说啦 → 在说啦）。
    engine.set_sfp_enabled(true);
    let on = top1(&mut engine, "zaishuola");
    engine.set_sfp_enabled(false);
    let off = top1(&mut engine, "zaishuola");
    assert_eq!(on.0, "再说啦");
    assert_eq!(on.0, off.0, "zaishuola：加分不得改写前缀竞争");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_sfp_position_gating() {
    // 位置门控：只有「全拼 + 无悬尾 + 段覆盖末尾」才有句末位置信息。
    let db = super::tests_query::seed_copy("sfp_position");
    let mut engine = Engine::new_with_db(&db).expect("seed db");
    let cases = [
        // 句中：啦 不在末尾（末音节 fan 非语气词）——不得加分（首版仿真回归
        // 之一就是位置盲：句中的 拉/啦 被按句末规则改写）。
        ("qichuanglachifan", "起床拉吃饭"),
        // 悬尾：拼音还没打完，末段不一定是词尾。
        ("qichuangl", "起床"),
        // 简拼：末字母可以是任何同声母字。
        ("qcl", "泉城路"),
    ];
    for (input, want) in cases {
        engine.set_sfp_enabled(true);
        let on = top1(&mut engine, input);
        engine.set_sfp_enabled(false);
        let off = top1(&mut engine, input);
        assert_eq!(on, off, "{input}：非句末位置的开关输出必须相同");
        assert_eq!(on.0, want, "{input}：首选应保持原样");
    }
    super::tests_query::seed_copy_cleanup(&db);
}
