//! 条件 DP 统计先验：三元插值语言模型。
//!
//! 替代 DP 转移打分里的手调加法先验（freq_score + context_bonus_dp），
//! 用归一化条件概率衡量「上文对候选的选择性」而非绝对共现次数——
//! 修复 raw-count 框架下高频弱指向搭配错配（有则/着个/台热了）的结构性缺陷。
//!
//! 分层：
//! - `interpolated_logp` / `map_lm_score`：纯函数，无 Engine 依赖，独立单测。
//! - `Engine::lm_prior_score`：查询编排（用户硬覆盖 → 种子条件概率 → ε 地板）。

use alloc::string::String;

/// unigram 分母：种子 x1dict_words 的 SUM(freq) 快照（约 186,581 词）。
/// 近似值即可——常数偏差对 logP 是整体平移，被 LM_FLOOR 定标吸收，
/// 词库扩容后无需同步更新（若规模翻倍以上再刷新）。
pub(crate) const TOTAL_FREQ: f64 = 159_574_919.0;

/// 插值权重（λ1 unigram / λ2 bigram / λ3 trigram）。
/// 离线定标结论：λ1↑λ3↓ 方向单调改善——trigram 表约 100k 条较稀疏（λ3 高 →
/// 噪声），unigram 是冷启动最稳的先验；λ1 过高则退回 freq 主导（同音字尾
/// 切分错误回归），0.6/0.3/0.1 为峰值。
pub(crate) const LM_LAMBDA1: f64 = 0.6;
pub(crate) const LM_LAMBDA2: f64 = 0.3;
pub(crate) const LM_LAMBDA3: f64 = 0.1;

/// 平滑地板：未命中的阶按 ε 计（log2(ε) = -20），防止 log2(0) 未定义。
/// 与 context_bonus 系的 log2(c+1) 平移不同——插值 LM 需要「未命中也要有负贡献」，
/// 否则未命中阶 log2(0+1)=0 反而变成满分。
pub(crate) const LM_EPS: f64 = 1.0 / 1_048_576.0; // 2^-20

/// logP → DP seg 分映射参数（离线定标：K=3.0、FLOOR=-14 为评测峰值，
/// 过低 LM 对比度丢失，过高 churn 放大）。
pub(crate) const LM_FLOOR: f64 = -14.0;
pub(crate) const LM_K: f64 = 3.0;
/// 下界 -16：**允许负分**。联合概率 P(path)=ΠP(seg|ctx)
/// 的对数可加性要求弱段扣分——多切一段就多一份负贡献，自然惩罚过度切分。
/// 若把弱段 clamp 成 0 会丢失该性质：单字（freq 高、bigram 强）的 LM 分
/// 系统性压过多字词，DP 最优路径退化成单字链。
/// 上界 32 保持与旧 freq_score(0-16)+context_bonus(0-16) 之和同量级。
pub(crate) const LM_MIN: i32 = -16;
pub(crate) const LM_MAX: i32 = 32;

/// 三元插值 log 概率（按可用阶归一化）。
///
/// **为什么归一化而非固定 λ + ε 地板**：trigram 表只有 100k 条，绝大多数转移
/// P3 未命中。固定 λ 下未命中阶贡献 λ3×log2(ε)=-10 的**平坦常数**——所有段一起
/// 被压到 FLOOR 附近，区分度被常数吃掉。
/// 归一化（deleted interpolation 思想）：未命中的阶不参与，权重按命中阶重新分配，
/// logP = Σλᵢ·log2(Pᵢ) / Σλᵢ（仅 Pᵢ>0 的阶）。P1 unigram 恒可用（base_freq+1>0），
/// 分母永不为 0（防御仍保留）。
pub(crate) fn interpolated_logp(p1: f64, p2: f64, p3: f64) -> f64 {
    let mut num = 0.0;
    let mut den = 0.0;
    if p3 > 0.0 {
        num += LM_LAMBDA3 * p3.max(LM_EPS).log2();
        den += LM_LAMBDA3;
    }
    if p2 > 0.0 {
        num += LM_LAMBDA2 * p2.max(LM_EPS).log2();
        den += LM_LAMBDA2;
    }
    if p1 > 0.0 {
        num += LM_LAMBDA1 * p1.max(LM_EPS).log2();
        den += LM_LAMBDA1;
    }
    if den == 0.0 {
        return LM_EPS.log2();
    }
    num / den
}

/// logP → DP seg 分：clamp(round(K × (logP − FLOOR)), LM_MIN, LM_MAX)。
/// 负分有效（见 LM_MIN 注释）：弱先验段扣分是联合概率切分惩罚的来源。
pub(crate) fn map_lm_score(logp: f64) -> i32 {
    ((logp - LM_FLOOR) * LM_K)
        .round()
        .clamp(LM_MIN as f64, LM_MAX as f64) as i32
}

/// collocation 伪 count 的分母下限。
///
/// 种子 bigram 未命中时回退 dict.collocation_freq 伪 count（clamp 1..8）。
/// 若 prev 不在种子表（total=0），直接相除会得到伪 count/1 = 虚高条件概率，
/// 用 64 作为「典型出度总质量」下限压住（种子 bigram 平均 count ≈ 12.6，
/// 出度≥5 的 prev total 普遍 >60）。
pub(crate) const COLLOCATION_TOTAL_FLOOR: u64 = 64;

/// 用户证据饱和常数（贝叶斯融合）：
/// 用户 bigram/trigram 命中时的概率按 Beta-Bernoulli 后验均值
/// count/(count+K) 计（与种子概率取 max），替代满概率 1.0 硬覆盖。
/// 数学性质：count=0 零影响；count=1 → 0.25（温和，单次误选不瞬间翻转
/// 排序）；K=3 次过半；9 次 0.75；饱和逼近 1 但保留种子强统计的保底
///（P_seed 高时不被拉低）。K=3 偏小是刻意取值——用户词库词频
/// 数量词前缀识别集（量词选择表 prev 侧类归一）。
///
/// 数词（一二两三四五六七八九十百千万亿几半）、序数（第）、指示/疑问
/// （这那哪每）、约量（数多整各）——这些字后面的单个量词对名词的选择规律
/// 与前缀无关：一件/两件/这件/几件/每件 后面接的都是同一批名词
/// （衣服/礼物/行李）。本集合只管识别候选形态（`clsel_key`）。
const CLSEL_PREFIX: &str = "一二两三四五六七八九十百千万亿几每这那哪半第整各数多";

/// 数量词前缀最长字数（「两百三十四件」这类 4 字以上前缀不归一，罕见且无证据可查）。
const CLSEL_PREFIX_MAX_CHARS: usize = 3;

/// 量词选择表在 `x1colloc` 里的键命名空间。
///
/// 表里的行以 `"clsel:" + 量词` 作 prev 入库（`clsel:件`），与真实词的键空间
/// 隔离：口语动宾通道（prev 是真词）与 `split_variant` 查不到它，只有
/// `clsel_key` 的归一查询经 [`crate::grammar::GrammarModel::colloc_count_ns`]
/// 命中。收益：`X1_CLSEL=0` 即**完全关断**（数据不会从别的通道漏出来），
/// 整表 `LIKE 'clsel%'` 可识别、可回滚。入库侧同前缀由构建脚本保证
///（两侧一致性由守护测试钉死）。
pub(crate) const CLSEL_NS: &str = "clsel:";

/// prev → 量词键（量词选择表的 prev 侧类归一）。
///
/// 返回 `prev` 里的量词切片，供 `colloc_count_ns` 拼命名空间键：
/// - **数量词**「前缀 1–3 字 + 单个非前缀字」（一件/两件/这件/第一个/各种）
///   → 末字（量词本身）：一件/两件/这件 共享「件」一份证据；
/// - **裸单字且非前缀字**（DP 把 一|件|衣服 逐字切分时的「件」）→ 该字本身
///   （是否真是量词由调用方的框架守卫裁定：前一段须为数量词成分或单字动词，
///   见 `Engine::classifier_evidence`——「停车|位|吗」的「位」不是量词）；
/// - 其余 `None`：空串；末字/裸字是前缀字（「一」「这」「一二」「三百」——
///   数词、指示词本身不是量词）；非前缀开头（「意见」）；前缀超长。
///
/// 识别只看形态、不查量词表：「一直」会返回 `Some("直")`，但「直」在表里
/// 没有行 → 0 证据——是否真量词由 `x1colloc` 有无 `clsel:X` 的行决定。
/// 返回值借用 `prev`，零堆分配（热路径：每个 DP 转移一次）。
pub(crate) fn clsel_key(prev: &str) -> Option<&str> {
    let (last_start, _) = prev.char_indices().next_back()?;
    let key = &prev[last_start..];
    if CLSEL_PREFIX.contains(key.chars().next()?) {
        return None; // 前缀字本身不是量词
    }
    if last_start == 0 {
        return Some(key); // 裸单字：非前缀字即候选量词（表里无行即 0 证据）
    }
    let prefix = &prev[..last_start];
    if prefix.chars().count() > CLSEL_PREFIX_MAX_CHARS
        || !prefix.chars().all(|c| CLSEL_PREFIX.contains(c))
    {
        return None;
    }
    Some(key)
}

/// `w` 是否为纯数量词成分（1–3 个数词/指示/疑问字：一/两/这/二十/三百）。
///
/// 裸量词证据的框架守卫用（见 `Engine::classifier_evidence`）：
/// 「数量字 + 量词」连用时，中间那个裸字才确实是量词。
pub(crate) fn clsel_quantity_prefix(w: &str) -> bool {
    let n = w.chars().count();
    (1..=CLSEL_PREFIX_MAX_CHARS).contains(&n) && w.chars().all(|c| CLSEL_PREFIX.contains(c))
}

/// 量词→名词选择表 DP 先验生产默认开关。
///
/// 冷启动门禁全正后默认开（种子副本三臂实测）：日常数量名探针 57.0%→81.6%
/// （158 条，修 39 坏 0）；6653 句评测修 16——其中 4 例（大哥问好 / 每个声明
/// 都值得尊重 / 这个共识问题 / 这片内容）两读法都成立、属合理歧义，按口径
/// **不计回归**，真错修复 12、真错新增 0；冷启动桶 1238→1245。原 500 句
/// 348→351（+3，逐例零回退），G1 同音绿词与同音歧义集和基线相同；
/// 关开关与无数据两臂 320 条探针输出逐字等于基线。`X1_CLSEL=0` 逃生口——表以
/// `clsel:` 命名空间入库，关掉即完全关断（口语动宾通道查不到这些行），与
/// `X1_ORAL_VO` 互不影响。构造期读一次进 Cell，热路径零 env 读
/// （grammar_micro 同 idiom）。
pub(crate) fn clsel_default_enabled() -> bool {
    !std::env::var("X1_CLSEL").map(|v| v == "0").unwrap_or(false)
}

/// 句末语气词槽在 `x1colloc` 里的键命名空间。
///
/// 行形态 (prev=`"sfp:"` + 前词粗类, curr=语气词, count=口语语料里该粗类的词
/// 以该语气词收尾的话轮数)。与 `clsel:` 同款隔离：真词键通道（口语动宾、
/// `split_variant`）查不到它，只有位置门控的
/// [`Engine::final_slot_bonus`](Self::final_slot_bonus) 经 `colloc_count_ns`
/// 命中——`X1_SFP=0` 即完全关断，整表 `LIKE 'sfp:%'` 可识别、可回滚。
/// 入库侧由构建脚本保证（两侧一致性由守护测试钉死）。
///
/// 表只表达「某粗类的词后面，某字能不能作为句末语气词收尾」（成句资格），
/// **不表达强弱**——计数只用于「有无」与「该粗类观测是否充分」两个判断。
pub(crate) const SFP_NS: &str = "sfp:";

/// 句末语气词白名单（与构建脚本的 PARTICLES 逐字同序，守护
/// 测试钉死）。排除 了/的/着/过（体貌/结构助词，另案）与 嘞/喽/哩（与
/// 累/楼/里 强竞争的方言字）。
pub(crate) const SFP_PARTICLES: [&str; 10] =
    ["吧", "呢", "啊", "呀", "啦", "嘛", "哦", "呗", "哈", "吗"];

/// `c` 是否句末语气词白名单成员。
pub(crate) fn is_sfp_particle(c: char) -> bool {
    SFP_PARTICLES.iter().any(|p| p.chars().eq([c]))
}

/// 粗类「在句末语气词上观测充分」的门槛：该粗类全部语气词格的计数和。
/// 缺格只在观测充分的粗类上才算否决（动词后从不以 呗 收尾是真规律）；
/// 观测不足的粗类（副词/方位词/连词/时间词，表里只有零星几格）缺格按
/// 语料覆盖缺口处理、不否决——否则「再说(c)啦」「等下(f)哈」会被无格否决，
/// 证据落到对手前驱上（实测回归：在说啦 / 登遐哈）。
pub(crate) const SFP_ATTESTED_MIN: u32 = 100;

/// 数字/数位字（句末语气词加分的数字否决用）：锚词全是数字字时，末音节的
/// 同音数字字按数字续读——「六十八」不读「六十吧」（实测回归）。
const NUMERAL_CHARS: &str = "〇零一二两三四五六七八九十百千万亿几";

/// 句末语气词加分的分值（DP 段分，加性、全表一个值）。
///
/// 量级：末音节的同音字之间只按 unigram 先验拉开 0–6 分（最大一对 被 7710 vs
/// 呗 700 约 6 分；拉 4100 vs 啦 1500 约 2.6 分），10 分足以让成立的语气词收尾
/// 胜出。剂量扫描（种子副本 6653 句，四道守卫齐全）：8 → 修 39 坏 0；
/// **10 → 修 40 坏 0**；12/14/16 → 修 39–41 坏 0，不再增长——取平台起点。
pub(crate) const SFP_BONUS: i32 = 10;

/// 句末语气词槽加分生产默认开关。
///
/// `X1_SFP=0` 逃生口。构造期读一次进 Cell，热路径零 env 读（同 idiom）。
pub(crate) fn sfp_default_enabled() -> bool {
    !std::env::var("X1_SFP").map(|v| v == "0").unwrap_or(false)
}

/// 口语动词-宾语搭配伪 count。
///
/// 与 collocation_freq 伪 count **同公式**：clamp(round(log2(c)/2), 1, 8)。
/// 口语共现计数（2..115）映射到伪 1..3——比 collocation（词频可达伪 8）
/// 剂量更小：词汇证据是稀疏定向补充，不是无差别撬平衡的语法先验
/// （POS backoff 失败的教训）。count=0 防御返回 1（调用方保证 >0）。
pub(crate) fn oral_vo_pseudo_count(count: u32) -> u64 {
    (((count as f64).log2().max(0.0) / 2.0).round() as u64).clamp(1, 8)
}

/// 口语动词-宾语 DP 先验生产默认开关。
///
/// 对照实测全正后默认开（pristine 347→348、G1 180→183、负 18→17，案例级零回归）。
/// `X1_ORAL_VO=0` 逃生口。与 X1_GRAMMAR_MICRO 同 idiom：构造期读一次进
/// Cell，热路径零 env 读。
pub(crate) fn oral_vo_default_enabled() -> bool {
    !std::env::var("X1_ORAL_VO")
        .map(|v| v == "0")
        .unwrap_or(false)
}

/// 虽不高但都是真人打的，具备高价值，话语权爬升要快。
pub(crate) const USER_EVIDENCE_K: f64 = 3.0;

impl crate::engine::Engine {
    /// DP 转移的 LM 先验分（替代旧 freq_score + context_bonus_dp）。
    ///
    /// `ctx`：上文切片，最后一个元素 = prev1（紧邻上文），倒数第二 = prev2。
    /// 空 ctx（句首段/简拼句首）→ P2=P3=ε，退化纯 unigram 先验。
    ///
    /// **用户硬覆盖**（「用户 > 种子」语义）：任一阶用户表命中
    /// （user word_bigram / user trigram count>0）→ 该阶概率按 1.0 计
    /// （log2(1)=0，该阶贡献拉满），完全不看种子。
    ///
    /// **Markov 假设**：只看紧邻 prev1/prev2，不遍历整个 context 栈
    /// （旧 context_bonus_dp 的 0.85 距离衰减多 prev 累加被插值替代）。
    /// 句首段的跨句衔接由调用方把 engine.context 作 ctx 传入保留。
    pub(crate) fn lm_prior_score(&self, ctx: &[String], text: &str, base_freq: u32) -> i32 {
        // P1 unigram 先验：词库 freq 占比（+1 平滑，freq=0 也有小正值）
        let p1 = (base_freq as f64 + 1.0) / (TOTAL_FREQ + 1.0);

        let prev1 = ctx.last().map(|s| s.as_str());
        let prev2 = if ctx.len() >= 2 {
            ctx.get(ctx.len() - 2).map(|s| s.as_str())
        } else {
            None
        };

        // P2 一阶条件概率
        let p2 = match prev1 {
            None => 0.0,
            Some(p1word) => {
                // 种子侧概率（bigram → collocation 伪 count → 0）
                let p_seed = {
                    let (raw, total) = self.freq.seed_bigram_count_and_total(p1word, text);
                    if raw > 0 {
                        (raw as f64 / total.max(raw as u64) as f64).min(1.0)
                    } else {
                        // 种子未命中 → collocation 伪 count 保底（上文+候选成词库词）
                        // 注：DP 路径暂不传候选拼音（curr_pinyin=""），跳过读音校验。
                        // 整句解码的候选由音节切分产生，读音与切分基本一致，误匹配风险低。
                        match self.dict.collocation_freq(p1word, text, "") {
                            Some(f) => {
                                let pseudo =
                                    (((f as f64).log2().max(0.0) / 2.0).round() as u64).clamp(1, 8);
                                pseudo as f64 / COLLOCATION_TOTAL_FLOOR as f64
                            }
                            None => {
                                // 第三级回退：x1colloc 口语共现伪 count 小剂量。只给有
                                // 搭配实据的 miss 补词汇证据（稀疏、定向），区别于
                                // 已证失败的 POS 无差别语法先验。两类证据各自开关、
                                // 键空间隔离：
                                // ① 口语动词-宾语（prev 是真词）：X1_ORAL_VO=0；
                                // ② 量词→名词选择表：prev 经 clsel_key
                                //    归一到量词后查 `clsel:件` 命名空间行（裸量词
                                //    另有框架守卫，见 classifier_evidence）：X1_CLSEL=0
                                //    完全关断。
                                let oral = if self.oral_vo_enabled.get() {
                                    self.grammar.colloc_count(p1word, text)
                                } else {
                                    0
                                };
                                let clsel = if self.clsel_enabled.get() {
                                    self.classifier_evidence(prev2, p1word, text)
                                } else {
                                    0
                                };
                                let c = oral.max(clsel);
                                if c > 0 {
                                    oral_vo_pseudo_count(c) as f64 / COLLOCATION_TOTAL_FLOOR as f64
                                } else {
                                    0.0
                                }
                            }
                        }
                    }
                };
                // 用户证据贝叶斯融合（替代满概率 1.0 硬覆盖）：Beta 后验饱和
                // count/(count+USER_EVIDENCE_K) 与种子概率取 max——count=0 时
                // p_user=0，max 退回纯种子（行为不变）；单次行为温和提升不瞬间
                // 翻转；种子强统计不被拉低。
                // TODO：P3（trigram）通道同款融合——表稀疏大多 miss，暂不动。
                let ucount = self.freq.user_word_bigram_count(p1word, text) as f64;
                let p_user = ucount / (ucount + USER_EVIDENCE_K);
                p_user.max(p_seed)
            }
        };

        // P3 二阶条件概率（仅 prev2 存在时查询，与旧 trigram 升级守卫一致）
        let p3 = match (prev2, prev1) {
            (Some(p2word), Some(p1word)) => {
                if self.trigram.count(p2word, p1word, text) > 0 {
                    // 用户硬覆盖（trigram_count_with_seed 的用户部分）
                    1.0
                } else {
                    // 走 trigram_count_with_seed 吃桶级会话缓存（避免每 DP 转移
                    // 一条 SQL）。else 分支里用户表必为 0，内部的用户优先分支
                    // 不会命中，返回值与直查种子等价。
                    let t = self.trigram_count_with_seed(p2word, p1word, text);
                    if t > 0 {
                        let total = self.trigram_context_total_cached(p2word, p1word);
                        (t as f64 / total.max(t as u64) as f64).min(1.0)
                    } else {
                        0.0
                    }
                }
            }
            _ => 0.0,
        };

        map_lm_score(interpolated_logp(p1, p2, p3))
    }

    /// 口语动词-宾语 DP 先验开关。生产默认由构造期
    /// `oral_vo_default_enabled()`（X1_ORAL_VO）决定；本入口供诊断/测试
    /// （与 set_grammar_micro_enabled 同 idiom）。
    pub fn set_oral_vo_enabled(&self, on: bool) {
        self.oral_vo_enabled.set(on);
    }

    /// 口语动词-宾语 DP 先验当前是否启用（诊断展示）。
    pub fn oral_vo_enabled(&self) -> bool {
        self.oral_vo_enabled.get()
    }

    /// 切换量词→名词选择表 DP 先验（诊断/测试；生产默认由构造期
    /// `clsel_default_enabled()` 即 `X1_CLSEL` 决定）。
    pub fn set_clsel_enabled(&self, on: bool) {
        self.clsel_enabled.set(on);
    }

    /// 量词→名词选择表 DP 先验当前是否启用（诊断展示）。
    pub fn clsel_enabled(&self) -> bool {
        self.clsel_enabled.get()
    }

    /// 量词选择表证据计数：prev 侧类归一 + 裸量词框架守卫。
    ///
    /// - **数量词 prev**（一件/两件/这件）：`clsel_key` 归一到量词后查
    ///   `clsel:` 命名空间行，不看 prev2。
    /// - **裸单字 prev**（DP 把 一|件|衣服 逐字切分）：只在两种框架里才算量词
    ///   ——① prev2 是数量词成分（一/两/这/二十：「数量字 + 量词」）；
    ///   ② prev2 是单字动词（买瓶水/喝杯茶/见个面：口语省「一」的 V+量+N，
    ///   汉语里要求单音节动词）。守卫来自实测回归：`停车|位|吗` 的「位」是
    ///   名词残片、`分享|只|腿` 的「只」是副词——裸字本身分不清词性，前一段
    ///   是不是数量字或单音节动词才是判据。
    ///
    /// 返回 x1colloc 计数（0 = 无证据，调用方不补分）。prev2 = None（ctx
    /// 只有一词）时裸量词恒无证据。
    pub(crate) fn classifier_evidence(&self, prev2: Option<&str>, prev1: &str, text: &str) -> u32 {
        let Some(cl) = clsel_key(prev1) else {
            return 0;
        };
        if prev1.chars().count() == 1 {
            let framed = match prev2 {
                Some(p2) => clsel_quantity_prefix(p2) || self.grammar.is_mono_verb(p2),
                None => false,
            };
            if !framed {
                return 0;
            }
        }
        self.grammar.colloc_count_ns(CLSEL_NS, cl, text)
    }

    /// 切换句末语气词槽加分（诊断/测试；生产默认由构造期
    /// `sfp_default_enabled()` 即 `X1_SFP` 决定）。
    pub fn set_sfp_enabled(&self, on: bool) {
        self.sfp_enabled.set(on);
    }

    /// 句末语气词槽加分当前是否启用（诊断展示）。
    pub fn sfp_enabled(&self) -> bool {
        self.sfp_enabled.get()
    }

    /// 句末语气词加分：`particle` 是末音节的单字读法，返回它
    /// 作为句末语气词是否成立的恒定加分（0 = 不加）。
    ///
    /// 位置门控在调用方（sentence.rs：全拼 + 无悬尾 + 段覆盖末尾；末位段边
    /// 全部入图后对 `best[n]` 统一施加，另有一道节点级**吸收守卫**——加分前的
    /// 最优路径以多字段收尾且末字不是语气词时不给任何人加分）。本函数的判据
    /// 全部挂在**锚词** `anchor`（语气词紧前面的那个词）上——单字段收尾取该
    /// 位置上**前缀分最高路径的末词**（词级证据自己选出的前驱），以语气词收尾
    /// 的多字段取段内语气词之前的部分（了吗 → 了），不看逐条前驱：
    /// - **类表**：锚词主导粗类 → 语气词 有 `sfp:` 行 → 成立；无行时，只有该
    ///   粗类在句末语气词上观测充分（全部语气词格计数和 ≥ `SFP_ATTESTED_MIN`）
    ///   才算否决，观测不足的粗类按覆盖缺口放行（见该常量注释）；
    /// - **对手守卫**：`rivals` 是末音节的**其余**单字读法（不含语气词自己），
    ///   其中任何一个与锚词之间有词级实据——成词库词（我爸/吃辣）或种子
    ///   bigram（小马|妈）→ 这个位置有词汇证据，不加分。语气词自己与锚词
    ///   成词（了吗/着呢/好嘛）是收尾成立的另一种形态，不是对手；
    /// - **数字否决**：锚词是数字串且同音字里有数字字 → 按数字续读
    ///   （六十八 不读 六十吧）。
    ///
    /// **四条对称性**——首版两轮实测回归（13 例）的总根因：加分一旦在竞争
    /// 路径之间不相等，末字这十几分就会反过来裁决别的东西。
    /// 1. **不挂逐条前驱**：按 (前驱, 末字) 取证时，粗类缺格 / 剂量差让前缀
    ///    竞争被改写（成功啦→呈贡啦、再说啦→在说啦）。前缀谁赢只该由前缀
    ///    自己的词级证据决定，槽位加分只在末字的同音读法之间做裁决。
    /// 2. **不走 P2 第三级回退**：双 miss 才补的证据，等于「语气词与前驱越
    ///    没有词级证据、加分越多」（亏着呢→亏折呢：着呢 成词走二级拿不到，
    ///    折呢 双 miss 拿到）。加分必须是独立于词级证据的加性项。
    /// 3. **单字段与「以该字结尾的多字段」同锚同值**：只给单字段加分会偏向
    ///    把语气词单独切出来的路径（排着呢 `[排][着呢]` → `[拍着][呢]`）；
    ///    对手集合混进语气词自己时，「了|吗」被 `了吗` 成词否决而「了吗」
    ///    不被否决（记住了吗 → 寄主了吗）。
    /// 4. **不吸走整词**：末音节本该并入前字成词时（小|妈妈、秃子|尾巴），
    ///    拆成「马|吗」「为|吧」的单字段拿到加分会压过整词（吸收守卫）。
    pub(crate) fn final_slot_bonus<'a>(
        &self,
        anchor: &str,
        particle: &str,
        rivals: impl Iterator<Item = &'a str>,
    ) -> i32 {
        if !self.sfp_enabled.get() {
            return 0;
        }
        debug_assert_eq!(particle.chars().count(), 1, "particle 必须是单字");
        if !particle.chars().next().is_some_and(is_sfp_particle) {
            return 0;
        }
        let Some(class) = self.grammar.word_class(anchor) else {
            return 0;
        };
        if self.grammar.colloc_count_ns(SFP_NS, class, particle) == 0 {
            let attested: u32 = SFP_PARTICLES
                .iter()
                .map(|p| self.grammar.colloc_count_ns(SFP_NS, class, p))
                .sum();
            if attested >= SFP_ATTESTED_MIN {
                return 0;
            }
        }
        let numeral_anchor =
            !anchor.is_empty() && anchor.chars().all(|c| NUMERAL_CHARS.contains(c));
        for r in rivals {
            // 对手与锚词之间有词级实据：成词库词（我爸/吃辣）或种子 bigram
            // （小马|妈，来自 小妈妈 的切分碎片）。首版曾因「成功|落」（成功落地
            // 的碎片）误拦而去掉 bigram——那是不对称加分时代的问题；统一否决下
            // 它只会「不加分」（保持原输出），不会改写前缀竞争。
            let has_lexical_evidence = self.dict.collocation_freq(anchor, r, "").is_some()
                || self.freq.seed_bigram_count_and_total(anchor, r).0 > 0;
            let is_numeral = numeral_anchor && r.chars().count() == 1 && NUMERAL_CHARS.contains(r);
            if has_lexical_evidence || is_numeral {
                return 0;
            }
        }
        SFP_BONUS
    }

    /// trigram 上下文总次数（P3 分母），带会话级缓存防同句重复 SQL。
    ///
    /// 缓存策略与 green_memo 同款：HashMap + 512 上限，满即整体 clear
    /// （会话级缓存，clear 后 SQL 按需重建，无正确性影响）。
    /// RefCell 内部可变性（engine 只在主线程使用）。
    fn trigram_context_total_cached(&self, prev2: &str, prev1: &str) -> u64 {
        let key = (prev2.to_string(), prev1.to_string());
        if let Some(&v) = self.trigram_total_cache.borrow().get(&key) {
            return v;
        }
        let v = self
            .storage
            .as_ref()
            .map(|s| s.seed_trigram_context_total(prev2, prev1) as u64)
            .unwrap_or(0);
        let mut cache = self.trigram_total_cache.borrow_mut();
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, v);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_interpolated_logp_full_hit() {
        // 三阶全满概率 → logP = 0（log2(1)=0）
        assert_eq!(interpolated_logp(1.0, 1.0, 1.0), 0.0);
    }

    #[test]
    fn test_interpolated_logp_eps_floor() {
        // 全未命中 → λ 加权的 log2(ε) = -20（λ 和为 1）
        let logp = interpolated_logp(0.0, 0.0, 0.0);
        assert!(
            (logp - (-20.0)).abs() < 1e-9,
            "全 miss 应 = -20，实际 {}",
            logp
        );
    }

    #[test]
    fn test_interpolated_logp_higher_order_sharper() {
        // 同概率下，命中高阶（λ3 大）比只命中低阶 logP 更高
        let tri = interpolated_logp(0.001, 0.01, 0.5);
        let uni_only = interpolated_logp(0.001, 0.0, 0.0);
        assert!(tri > uni_only);
    }

    #[test]
    fn test_map_lm_score_bounds() {
        assert_eq!(map_lm_score(0.0), LM_MAX, "logP=0（满概率）应顶格");
        assert_eq!(
            map_lm_score(-100.0),
            LM_MIN,
            "极弱先验应压到下界（负分有效）"
        );
        assert_eq!(map_lm_score(LM_FLOOR), 0, "FLOOR 处恰好 0 分");
        // 单调性：logP 越高分越高
        assert!(map_lm_score(-4.0) > map_lm_score(-12.0));
        // 弱于 FLOOR 的先验得负分（联合概率切分惩罚的来源）
        assert!(map_lm_score(-20.0) < 0);
    }

    #[test]
    fn test_lm_score_typical_sentence_word() {
        // 典型句中词：unigram 中频（freq≈1000 → P1≈6e-6 → log2≈-17.3），
        // bigram 强条件（P2=0.1 → -3.3），trigram 未命中（ε → -20）。
        // logP = 0.5×(-20) + 0.3×(-3.3) + 0.2×(-17.3) ≈ -14.5 → 分 ≈ 6
        let logp = interpolated_logp(1000.0 / TOTAL_FREQ, 0.1, 0.0);
        let score = map_lm_score(logp);
        assert!((0..=LM_MAX).contains(&score));
        assert!(score > 0, "有 bigram 条件支撑的词应有正分，实际 {}", score);
    }
}
