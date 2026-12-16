//! Engine 测试 · 的/地/得 槽词级模型。
//!
//! 机制见 `grammar/tests_de_ctx.rs`（合成数据的单元测试）；本文件是种子数据
//! 端到端：表随种子装载、日常短语的冷启动读法、开关逐字可逆。
//!
//! 守护三点：
//! 1. 种子装载：`x1de_ctx` 行数与引擎内表一致，锚点语境查得到；
//! 2. 冷启动：定中结构出「的」（新的挑战 / 重要的决定 / 平淡的考验）、
//!    补语结构出「得」（滚得快 / 进行得非常顺利）；
//! 3. 可逆与不回退：清空词级表后逐字回到旧输出；既有的正确读法（认真地思考、
//!    用力地推、慢慢地走）、探针里原本正确的读法、锚点全部不变。
//!
//! 报数口径（既定规则）：合理歧义不算错。「旧输出」列是机制
//! 关闭时的首选，断言只用于钉住可逆性，不代表它是唯一错误读法。
//!
//! 副本一律走 seed_copy（绝不直接开仓库种子）。

use super::*;

fn top1(engine: &mut Engine, input: &str) -> String {
    engine.clear_context();
    engine
        .process(input)
        .first()
        .map(|c| c.text.to_string())
        .unwrap_or_default()
}

#[test]
fn test_de_ctx_loaded_from_seed() {
    let db = super::tests_query::seed_copy("de_ctx_load");
    let engine = Engine::new_with_db(&db).expect("seed db");
    assert!(
        engine.grammar.has_de_ctx(),
        "种子已并入 x1de_ctx，模型应可用"
    );
    let loaded = engine.grammar.de_ctx_len();
    assert!(loaded >= 5_000, "词级表行数异常：{loaded}");

    // 装载行数 == 表行数（入库侧 level/k1/k2 三列 → 引擎侧一枚哈希键）。
    let conn = rusqlite::Connection::open(&db).expect("open seed copy");
    let in_db: u32 = conn
        .query_row("SELECT COUNT(*) FROM x1de_ctx", [], |r| r.get(0))
        .expect("count x1de_ctx");
    drop(conn);
    assert_eq!(in_db as usize, loaded, "引擎装载行数必须等于表行数");

    // 锚点语境：定中（的）、状中（地）、补语（得）各查得到。
    let variants = |w: &[&str]| {
        let words: Vec<String> = w.iter().map(|s| s.to_string()).collect();
        engine.grammar.de_variant_list(&words)
    };
    assert!(variants(&["滚", "的", "快"]).contains(&(1, "得")));
    assert!(variants(&["认真", "的", "思考"]).contains(&(1, "地")));
    // 名动词（挑战）按名词：定中结构的 的 不再被改成 地。
    assert!(variants(&["新", "的", "挑战"]).is_empty());
    assert!(variants(&["重要", "的", "决定"]).is_empty());
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_de_ctx_cold_start_end_to_end() {
    let db = super::tests_query::seed_copy("de_ctx_e2e");
    let mut engine = Engine::new_with_db(&db).expect("seed db");
    // (输入, 开启态, 关闭态 = 旧输出)
    let cases = [
        // 定中结构：形容词 + 的 + 名词/名动词（旧模型按主导词性判成状中）
        ("yinglaixindetiaozhan", "迎来新的挑战", "迎来新地挑战"),
        // 关闭态随种子变：这句在回退模型下读回「新地」（快照随种子更新，
        // 不据此改引擎）。关闭态 16 条已逐条复核：仅此条变化，其余 15 条
        // （含同为定中的「迎来新地挑战」）逐字不变。
        (
            "gongsizhidinglexindekaoqinzhidu",
            "公司制定了新的考勤制度",
            "公司制定了新地考勤制度",
        ),
        // 关闭态随种子变：并入本机用户词后，关闭词级表时这句也读对了
        // （开/关同输出）——与上文「干净利落」「贵得离谱」两例同一处理
        // （关闭态旧输出快照随种子更新，不据此改引擎）。
        (
            "shequjianshelexindehuodongzhongxin",
            "社区建设了新的活动中心",
            "社区建设了新的活动中心",
        ),
        (
            "hunyinjingdeqipingdandekaoyan",
            "婚姻经得起平淡的考验",
            "婚姻经得起平淡地考验",
        ),
        (
            "zhenguideheyingguazaishufang",
            "珍贵的合影挂在书房",
            "珍贵地合影挂在书房",
        ),
        (
            "wendingfahuijiushizuihaodebaoleng",
            "稳定发挥就是最好的爆冷",
            "稳定发挥就是最好地爆冷",
        ),
        (
            "zuikunnandejiushizuiweidade",
            "最困难的就是最伟大的",
            "最困难地就是最伟大的",
        ),
        (
            "zhongyaodegongzuotongzhibieyongmisong",
            "重要的工作通知别用密送",
            "重要地工作通知别用密送",
        ),
        ("zhendebuyong", "真的不用", "真地不用"),
        // 补语结构：动词 + 得（「得」词频低，旧模型下常在 DP 剪枝时就没了）
        // 关闭态随种子变：并入本机用户词后，下面这两句关闭词级表也读对
        // （开/关同输出，同上「新的活动中心」一例）。
        ("lixigundekuai", "利息滚得快", "利息滚得快"),
        (
            "shoushujinxingdefeichangshunli",
            "手术进行得非常顺利",
            "手术进行得非常顺利",
        ),
        ("womenjiedewan", "我们接得晚", "我们接的完"),
        ("jintiandehuikaideduan", "今天的会开得短", "今天的会开的端"),
        // 关闭态随种子变：「干净利落」在生成式剪枝中被删，回退模型下
        // 「干净+利落」输给同音的「干警」；开启态靠「得 + 干净」词级证据读对。
        // 组合片段剪枝后关闭态也读对了（干扰它的片段被剪），开/关同输出。
        (
            "zhebishengyizuodeganjingliluo",
            "这笔生意做得干净利落",
            "这笔生意做得干净利落",
        ),
        ("zhidezaiqu", "值得再去", "值的灾区"),
        // 关闭态随种子变：这句原先输给同音整词「贵德」（青海县名，freq 1755）；
        // 按用户黑名单删掉该词条后关闭态也读对了，开/关同输出。
        (
            "yinweidongtiandecaijiaguidelipu",
            "因为冬天的菜价贵得离谱",
            "因为冬天的菜价贵得离谱",
        ),
    ];
    let mut off_cases = Vec::new();
    for (input, want, off_expect) in cases {
        let top_on = top1(&mut engine, input);
        assert_eq!(top_on, want, "{input}：开启态首选应为期望句");
        off_cases.push((input, off_expect));
    }
    // 词内末字（轻轻|的|房 → 轻轻|地|放）：连带把后面的同音字也带对了。
    assert_eq!(top1(&mut engine, "qingqingdefang"), "轻轻地放");

    // 可逆：清空词级表 = 老库 / X1_DE_CTX=0 的回退态，逐字回到旧输出。
    engine.grammar.clear_de_ctx_for_test();
    assert!(!engine.grammar.has_de_ctx());
    let mut drift: Vec<String> = Vec::new();
    for (input, off_expect) in off_cases {
        let got = top1(&mut engine, input);
        if got != off_expect {
            drift.push(format!("{input}: 期望「{off_expect}」实际「{got}」"));
        }
    }
    assert!(
        drift.is_empty(),
        "关闭态应逐字回到旧输出（快照随种子更新）：
  {}",
        drift.join(
            "
  "
        )
    );
    assert_eq!(top1(&mut engine, "qingqingdefang"), "轻轻的房");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_de_ctx_keeps_existing_correct_readings() {
    // 不回退：既有正确读法、日常短语里本来就对的读法、锚点，
    // 开关两态逐字相同。
    let db = super::tests_query::seed_copy("de_ctx_keep");
    let mut engine = Engine::new_with_db(&db).expect("seed db");
    let cases = [
        // 状中结构出「地」
        ("renzhendesikao", "认真地思考"),
        ("yonglidetui", "用力地推"),
        ("manmandezou", "慢慢地走"),
        ("jingjingdeting", "静静地听"),
        ("nulidegongzuo", "努力地工作"),
        // 名词前的「的」
        ("renzhendetaidu", "认真的态度"),
        ("haodetianqi", "好的天气"),
        ("kuailedeshiguang", "快乐的时光"),
        ("weidadechengjiu", "伟大的成就"),
        // 补语「得」
        ("zoudekuai", "走得快"),
        ("paodekuai", "跑得快"),
        ("xiedehao", "写得好"),
        // 锚点
        ("chulaihebeichaba", "出来喝杯茶吧"),
        ("yirenliushiba", "一人六十八"),
        ("songshuweiba", "松鼠尾巴"),
    ];
    for (input, want) in cases {
        assert_eq!(
            top1(&mut engine, input),
            want,
            "{input}：开启态首选应保持原样"
        );
    }
    engine.grammar.clear_de_ctx_for_test();
    for (input, want) in cases {
        assert_eq!(
            top1(&mut engine, input),
            want,
            "{input}：关闭态首选应保持原样"
        );
    }
    super::tests_query::seed_copy_cleanup(&db);
}
