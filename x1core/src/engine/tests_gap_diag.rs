//! G1 生成缺口逐例根因诊断（测量测试，不 assert 阈值）。
//!
//! 运行：cargo test -p x1core --release --lib g1_gap_diagnosis -- --nocapture
//! TSV → target/test-tmp/g1_gap_diag/gap_diagnosis.tsv；统计打印。
//! 只读种子副本，零行为变化。
//!
//! 分类（互斥，优先级自上而下）：
//!   OOV / SEG / SCORE-BIGRAM / SCORE-COLLOC / SCORE-STRUCT / SEMANTIC

use super::*;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};

struct DiagRow {
    subset: String,
    input: String,
    positive: String,
    class: &'static str,
    evidence: String,
}

/// 贪心最长匹配分词（词库正向匹配）；返回 (segments, oov_runs)。
/// OOV 判据：≥2 个**连续单字段**拼成的串不在词库且
/// 不含功能词（的了着过吗呢吧啊呀嘛哦…）→ 疑似 OOV 词（如 罚元=罚/元）。
/// 单纯单字回退（功能词/合法单字词）不算 OOV——单字链本身可生成，
/// 其落败归 SCORE/SEMANTIC。多音字按词库收录形态匹配。
fn segment_words(engine: &Engine, text: &str) -> (Vec<String>, Vec<String>) {
    // 功能词/虚词素（助词/语气/能愿/否定/指代/数词/程度/范围/时间副词/
    // 方位/量词/介连/文言虚字等）：连续单字段含这些 → 合法单字链（非 OOV 词）。
    // 仅实词素连续才疑似 OOV 词。诊断标注用（非生产逻辑），人工审治疗地图。
    const PARTICLES: &str = "的了着过吗呢吧啊呀嘛哦噢喔啦咯喽呗哈耶诶呐\
        不没无非莫勿别未否弗微靡\
        可可能够会要想要得敢肯愿意应应该当须需\
        这那此该其某每各另别他她它我你您咱谁\
        一二三四五六七八九十百千万亿几俩半\
        很太挺最更越愈格外分外十分尤其特别相当颇稍略微\
        都全总仅只才就还再又也便即乃则而况且并共\
        却倒偏竟居然忽然突然终于早已已经曾经正在将要快要\
        上下里中内外前后左右间旁\
        个只条张件位名种样次回遍趟番阵场顿\
        之乎者也矣焉哉以于为而与及或且乃若夫盖惟唯\
        被把将从向对对于关于至于由自打自从往朝沿循依照按照根据通过经过";
    let chars: Vec<char> = text.chars().collect();
    // (段文本, 是否单字)
    let mut segs: Vec<(String, bool)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let mut matched = None;
        for len in (1..=8.min(chars.len() - i)).rev() {
            let w: String = chars[i..i + len].iter().collect();
            if engine.dict.freq_for_text(&w).is_some() {
                matched = Some((w, len));
                break;
            }
        }
        match matched {
            Some((w, len)) => {
                let single = len == 1;
                segs.push((w, single));
                i += len;
            }
            None => {
                let c: String = chars[i..i + 1].iter().collect();
                segs.push((c, true));
                i += 1;
            }
        }
    }
    // 扫描连续单字段 → OOV run 判定
    let mut oov = Vec::new();
    let mut k = 0;
    while k < segs.len() {
        if segs[k].1 {
            let mut j = k;
            while j < segs.len() && segs[j].1 {
                j += 1;
            }
            // 仅 2 字 run（≥3 字跨短语，不可靠——获轻判/之跪批 类误报）。
            if j - k == 2 {
                let run: String = segs[k..j].iter().map(|s| s.0.as_str()).collect();
                let has_particle = run.chars().any(|c| PARTICLES.contains(c));
                if !has_particle && engine.dict.freq_for_text(&run).is_none() {
                    oov.push(run);
                }
            }
            k = j;
        } else {
            k += 1;
        }
    }
    (segs.into_iter().map(|s| s.0).collect(), oov)
}

/// 转移结构分量（word_adjust - single_penalty），口径同 sentence.rs DP：
/// is_word（≥2字在库）: (k-1)*2 + 3 + (k>=3 ? (k-2)*12 : 0)；否则 -4-3。
fn struct_adjust(engine: &Engine, word: &str) -> i32 {
    let k = word.chars().count() as i32;
    let is_word = engine.dict.freq_for_text(word).is_some() && k >= 2;
    if is_word {
        (k - 1) * 2 + 3 + if k >= 3 { (k - 2) * 12 } else { 0 }
    } else {
        -4 - 3
    }
}

/// SEG 断点归因（词格探针 `diag_lattice`）。
///
/// 对齐：正句文本 × 输入音节做 BFS，边 = 词库词且其某读音（按空格拆音节）等于
/// 对应输入音节（全拼口径 字数=音节数，单词 ≤4 音节同 MAX_WORD_SYLLABLES）。
/// 取一条对齐后逐边核对是否进入 DP picks，第一条不在的边即断点。
/// 子类：
///   SEG-EARLY   探针无记录（DP 未构建词格：整词短路/其它早退）
///   SEG-ALIGN   不存在合法对齐（正句所需读音与输入音节不符）
///   SEG-CANDS   断点词不在该段候选（query 未返回 / 截断 50 外 / 段过滤）
///   SEG-PRIMARY 断点词在候选但单字非主音（is_primary 过滤）
///   SEG-QUOTA   断点词合法但被段配额挤出（词段 3 / 单字段 4，sentence.rs）
///   SEG-BEAM    所有边都在 picks，组合仍未进枚举（TOP_N / 文本去重）
fn seg_breakdown(
    engine: &Engine,
    db: &str,
    syls: &[&str],
    positive: &str,
) -> (&'static str, String) {
    use std::collections::{BTreeSet, HashMap};

    let lattice = engine.diag_lattice.borrow();
    if lattice.is_empty() {
        return ("SEG-EARLY", "词格探针无记录（DP 未构建词格）".into());
    }

    // 词 → 读音列表（直接查副本 x1dict_words，与词库口径一致；lazy 缓存）。
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open seed copy");
    let mut readings: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    let mut readings_of = |w: &str| -> Vec<Vec<String>> {
        if let Some(r) = readings.get(w) {
            return r.clone();
        }
        let mut stmt = conn
            .prepare("SELECT pinyin FROM x1dict_words WHERE simplified = ?1")
            .expect("prepare");
        let rs: Vec<Vec<String>> = stmt
            .query_map([w], |row| row.get::<_, String>(0))
            .expect("query")
            .filter_map(|r| r.ok())
            .map(|p| p.split_whitespace().map(|s| s.to_string()).collect())
            .collect();
        readings.insert(w.to_string(), rs.clone());
        rs
    };

    let chars: Vec<char> = positive.chars().collect();
    let n = syls.len();

    // 某词在某段 (j,k) 的候选状态：None = 不在段候选；Some(primary, in_picks)。
    // 同 (j,k) 多条记录取并集（任一记录入选即入选）。
    let state_of = |j: usize, k: usize, w: &str| -> Option<(bool, bool)> {
        let mut out: Option<(bool, bool)> = None;
        for (i, kk, rows) in lattice.iter() {
            if *i != j || *kk != k {
                continue;
            }
            if let Some((_, p, pick)) = rows.iter().find(|(t, _, _)| t == w) {
                let (pp, got) = out.unwrap_or((*p, false));
                out = Some((pp, got || *pick));
            }
        }
        out
    };
    let seg_picks = |j: usize, k: usize| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for (i, kk, rows) in lattice.iter() {
            if *i == j && *kk == k {
                for r in rows.iter().filter(|r| r.2) {
                    if !v.contains(&r.0) {
                        v.push(r.0.clone());
                    }
                }
            }
        }
        v
    };

    // 合法边：(j,c) --词 w(k字/k音节)--> (j+k,c+k)。仅当词库收录该词且读音匹配。
    let mut legal_edges = |j: usize, c: usize| -> Vec<(usize, String)> {
        let mut out = Vec::new();
        if j > n || c > chars.len() {
            return out;
        }
        let max_k = 4
            .min(n.saturating_sub(j))
            .min(chars.len().saturating_sub(c));
        for k in 1..=max_k {
            let w: String = chars[c..c + k].iter().collect();
            let seg: Vec<String> = syls[j..j + k].iter().map(|s| s.to_string()).collect();
            if readings_of(&w).contains(&seg) {
                out.push((k, w));
            }
        }
        out
    };

    // 第一遍：不限 picks，合法对齐是否可达句尾。
    let mut reach: BTreeSet<(usize, usize)> = BTreeSet::new();
    reach.insert((0, 0));
    let mut stack = vec![(0usize, 0usize)];
    while let Some((j, c)) = stack.pop() {
        for (k, _) in legal_edges(j, c) {
            if reach.insert((j + k, c + k)) {
                stack.push((j + k, c + k));
            }
        }
    }
    let goal = (n, chars.len());
    if !reach.contains(&goal) {
        return (
            "SEG-ALIGN",
            format!(
                "正句与音节无合法对齐 | 最远可达音节位={}/{} | 切分={}",
                reach.iter().map(|(j, _)| *j).max().unwrap_or(0),
                n,
                syls.join("-")
            ),
        );
    }

    // 第二遍：ok[(j,c)] = **正句前 c 个字**能切成若干段且每段均入选 picks。
    // 必须按正句文本递推——位置可达不代表入选的是正句的字（可能是同音字占位），
    // 用位置可达会把配额断点误判成 BEAM。
    let mut ok: BTreeSet<(usize, usize)> = BTreeSet::new();
    ok.insert((0, 0));
    let mut stack = vec![(0usize, 0usize)];
    while let Some((j, c)) = stack.pop() {
        for (k, w) in legal_edges(j, c) {
            if state_of(j, k, &w).map(|s| s.1).unwrap_or(false) && ok.insert((j + k, c + k)) {
                stack.push((j + k, c + k));
            }
        }
    }
    if ok.contains(&goal) {
        return (
            "SEG-BEAM",
            format!(
                "正句各段均入词格，但组合未进枚举（TOP_N/去重） | 切分={}",
                syls.join("-")
            ),
        );
    }

    // 不可达 → 找断点：从 ok 状态出发的第一条未入选**正句边**，取音节位置最靠后者
    //（最能说明卡点）。只看该边之后仍合法可达句尾的边。
    let mut best: Option<(usize, usize, String, &'static str, String)> = None;
    for &(j, c) in &ok {
        for (k, w) in legal_edges(j, c) {
            if !reach.contains(&(j + k, c + k)) {
                continue; // 这条边之后到不了句尾，不算卡点
            }
            let (class, why) = match state_of(j, k, &w) {
                None => (
                    "SEG-CANDS",
                    "不在段候选（query 未返回/截 50 外/段过滤）".to_string(),
                ),
                Some((_, true)) => continue,
                Some((is_primary, false)) => {
                    let cl = if k == 1 && !is_primary {
                        "SEG-PRIMARY"
                    } else {
                        "SEG-QUOTA"
                    };
                    (cl, format!("未入选（primary={is_primary}）"))
                }
            };
            if best.as_ref().map(|b| j > b.0).unwrap_or(true) {
                let picks = seg_picks(j, k);
                best = Some((
                    j,
                    k,
                    w.clone(),
                    class,
                    format!("{why} | 段picks=[{}]", picks.join(",")),
                ));
            }
        }
    }
    match best {
        Some((j, k, w, class, why)) => (class, format!("断点#{j}「{w}」({k}音节) {why}")),
        None => (
            "SEG-BEAM",
            "未找到断点但句尾不可达（需人工核对）".to_string(),
        ),
    }
}

fn diagnose(engine: &Engine, db: &str, subset: &str, input: &str, positive: &str) -> DiagRow {
    let syls = engine.syllable_segmentation(input);
    let refs: Vec<&str> = syls.iter().map(|s| s.as_str()).collect();
    // 词格探针：清空后开启，记录本次 decode 的每段候选快照。
    engine.diag_lattice.borrow_mut().clear();
    engine.diag_lattice_on.set(true);
    let (_, paths) = engine.decode_sentence_paths(input, &refs, false, false, 64);
    engine.diag_lattice_on.set(false);

    let pos_path = paths.iter().find(|p| p.text == positive);
    let top1 = paths.first();
    let (pos_segs, oov) = segment_words(engine, positive);

    // ── 优先级 1: OOV ──
    if !oov.is_empty() {
        return DiagRow {
            subset: subset.into(),
            input: input.into(),
            positive: positive.into(),
            class: "OOV",
            evidence: format!("OOV段={} | 分词={}", oov.join(","), pos_segs.join("/")),
        };
    }

    // ── 优先级 2: SEG（正句路径未枚举）→ 断点归因 ──
    let pos_path = match pos_path {
        None => {
            let seg_str = syls.join("-");
            let top1_txt = top1.map(|p| p.text.as_str()).unwrap_or("<无>");
            // <3 音节 DP 不触发（MIN_SYLLABLES=3 边界）——标注供人工识别。
            let note = if syls.len() < 3 {
                " | <3音节DP未触发"
            } else {
                ""
            };
            let (sub, why) = seg_breakdown(engine, db, &refs, positive);
            return DiagRow {
                subset: subset.into(),
                input: input.into(),
                positive: positive.into(),
                class: sub,
                evidence: format!(
                    "{why} | 切分={seg_str} | top1={top1_txt} | paths={}{}",
                    paths.len(),
                    note
                ),
            };
        }
        Some(p) => p,
    };

    // ── 优先级 3-6: SCORE-* / SEMANTIC ──
    let top1 = top1.expect("有正句路径必有 top1");
    let (class, evidence) = compare_paths(
        engine,
        &pos_path.words,
        &top1.words,
        pos_path.score,
        top1.score,
    );
    // 锚定真实 DP 总分（SentencePath.score）——lm 和是重算近似，真实总分差
    // 揭示非 LM 分量（recent/grammar/结构）贡献，防口径漂移误判。
    let evidence = format!(
        "正DP分={} topDP分={} | {}",
        pos_path.score, top1.score, evidence
    );
    DiagRow {
        subset: subset.into(),
        input: input.into(),
        positive: positive.into(),
        class,
        evidence,
    }
}

/// 单转移证据快照（真实函数直调，不重建概率公式）。
#[derive(Default)]
struct TransitionEv {
    bigram: u32,         // seed_bigram_count_and_total.0（含 equiv 半权）
    colloc: Option<u32>, // collocation_freq（词库组合词）
    oral: u32,           // grammar.colloc_count（口语搭配）
    trigram: u32,        // trigram.count（需 prev2）
    lm: i32,             // lm_prior_score 映射总分
    adj: i32,            // 结构分量
}

fn transition_ev(engine: &Engine, ctx: &[String], word: &str) -> TransitionEv {
    let prev1 = ctx.last().map(|s| s.as_str()).unwrap_or("");
    let prev2 = if ctx.len() >= 2 {
        ctx.get(ctx.len() - 2).map(|s| s.as_str()).unwrap_or("")
    } else {
        ""
    };
    let base_freq = engine.dict.freq_for_text(word).unwrap_or(0);
    let bigram = if prev1.is_empty() {
        0
    } else {
        engine.freq.seed_bigram_count_and_total(prev1, word).0
    };
    let colloc = if prev1.is_empty() {
        None
    } else {
        engine.dict.collocation_freq(prev1, word, "")
    };
    let oral = if prev1.is_empty() {
        0
    } else {
        engine.grammar.colloc_count(prev1, word)
    };
    let trigram = if prev2.is_empty() || prev1.is_empty() {
        0
    } else {
        engine.trigram.count(prev2, prev1, word)
    };
    let lm = engine.lm_prior_score(ctx, word, base_freq);
    let adj = struct_adjust(engine, word);
    TransitionEv {
        bigram,
        colloc,
        oral,
        trigram,
        lm,
        adj,
    }
}

/// 逐转移对比正句路径 vs Top1 路径，按优先级归类。
/// 对齐口径：按转移索引对齐；同词转移跳过；词数差异本身是 STRUCT 信号。
/// pos_dp/top_dp = 真实 DP 总分（SentencePath.score），用于「LM 占优却输」
/// 的非 LM 分量_override 判定（recent/grammar/结构，归 SCORE-STRUCT）。
fn compare_paths(
    engine: &Engine,
    pos: &[String],
    top: &[String],
    pos_dp: i32,
    top_dp: i32,
) -> (&'static str, String) {
    let mut ctx_p: Vec<String> = Vec::new();
    let mut ctx_t: Vec<String> = Vec::new();
    let mut ev_p: Vec<TransitionEv> = Vec::new();
    let mut ev_t: Vec<TransitionEv> = Vec::new();
    for w in pos {
        ev_p.push(transition_ev(engine, &ctx_p, w));
        ctx_p.push(w.clone());
    }
    for w in top {
        ev_t.push(transition_ev(engine, &ctx_t, w));
        ctx_t.push(w.clone());
    }

    // 收集所有非对称转移（不止第一个——避免 的/地 早期差异掩盖 步伐/补发 主缺口）。
    // 分类按证据类型优先级（类级证据 > 结构 > 语义）；证据列列出全部非对称转移。
    let n = ev_p.len().max(ev_t.len());
    let mut asym_details: Vec<String> = Vec::new();
    let mut has_bigram = false;
    let mut has_colloc = false;
    let mut has_struct = false;
    for i in 0..n {
        let pw = pos.get(i).map(|s| s.as_str()).unwrap_or("<缺>");
        let tw = top.get(i).map(|s| s.as_str()).unwrap_or("<缺>");
        if pw == tw {
            continue;
        }
        let p = ev_p.get(i);
        let t = ev_t.get(i);
        let (pb, tb) = (
            p.map(|e| e.bigram).unwrap_or(0),
            t.map(|e| e.bigram).unwrap_or(0),
        );
        let (pc, tc) = (
            p.and_then(|e| e.colloc).unwrap_or(0),
            t.and_then(|e| e.colloc).unwrap_or(0),
        );
        let (po, to) = (
            p.map(|e| e.oral).unwrap_or(0),
            t.map(|e| e.oral).unwrap_or(0),
        );
        let (pt, tt) = (
            p.map(|e| e.trigram).unwrap_or(0),
            t.map(|e| e.trigram).unwrap_or(0),
        );
        let (pa, ta) = (p.map(|e| e.adj).unwrap_or(0), t.map(|e| e.adj).unwrap_or(0));

        // 方向感知：仅当证据偏袒错词（top 侧更强）才归因该类型。
        // 正句被偏袒却仍输 → 不是该证据的锅（归 STRUCT/SEMANTIC 兜底）。
        if tb > pb || tt > pt {
            has_bigram = true;
        }
        if tc > pc || to > po {
            has_colloc = true;
        }
        if ta > pa {
            has_struct = true;
        }
        asym_details.push(format!(
            "#{i} {pw}/{tw} bg{pb}/{tb} col{pc}/{tc} or{po}/{to} tg{pt}/{tt} adj{pa}/{ta}"
        ));
    }
    if pos.len() != top.len() {
        has_struct = true;
        asym_details.push(format!("段数 {}/{}", pos.len(), top.len()));
    }

    // 非 LM 分量 override：正句 LM 和占优却输掉真实 DP 总分 → 败因在
    // 非词汇分量（recent_bonus/grammar patterns/结构），归 SCORE-STRUCT。
    // （步伐/好的呀 类：词汇证据偏袒正句，但 recent/grammar 把错路径抬上去。）
    let pos_lm: i32 = ev_p.iter().map(|e| e.lm).sum();
    let top_lm: i32 = ev_t.iter().map(|e| e.lm).sum();
    if pos_lm > top_lm && pos_dp < top_dp {
        has_struct = true;
        asym_details.push(format!(
            "非LMoverride(lm和{pos_lm}>{top_lm}但DP分{pos_dp}<{top_dp})"
        ));
    }

    let class = if has_bigram {
        "SCORE-BIGRAM"
    } else if has_colloc {
        "SCORE-COLLOC"
    } else if has_struct {
        "SCORE-STRUCT"
    } else {
        "SEMANTIC"
    };
    let detail = if asym_details.is_empty() {
        "全转移证据对称（真语义缺口）".to_string()
    } else {
        asym_details.join(" ; ")
    };
    let summary = format!("{detail} | 正lm和={pos_lm} top_lm和={top_lm}");
    (class, summary)
}

#[test]
fn g1_gap_diagnosis() {
    let db = super::tests_query::seed_copy("gap_diag");
    let mut engine = Engine::new_with_db(&db).expect("open engine");
    engine.set_smart_word_zh_enabled(false);

    let out_dir = crate::test_tmp::dir().join("g1_gap_diag");
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    let cases_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/eval/green_homophone.tsv"
    );
    let f = std::fs::File::open(cases_path).expect("open cases");
    let mut rows: Vec<DiagRow> = Vec::new();
    let mut stats: HashMap<&str, usize> = HashMap::new();
    for line in BufReader::new(f).lines() {
        let line = line.unwrap();
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let (subset, input, positive) = (cols[0], cols[1], cols[2]);
        engine.clear_context();
        let cands = engine.process(input);
        if cands.iter().any(|c| c.text.as_ref() == positive) {
            continue; // 非生成缺口
        }
        let row = diagnose(&engine, &db, subset, input, positive);
        *stats.entry(row.class).or_default() += 1;
        rows.push(row);
    }

    let tsv = out_dir.join("gap_diagnosis.tsv");
    let mut content = String::from("# subset\tinput\tpositive\tclass\tevidence\n");
    for r in &rows {
        content.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            r.subset, r.input, r.positive, r.class, r.evidence
        ));
    }
    std::fs::write(&tsv, &content).expect("write tsv");

    eprintln!("=== G1 生成缺口诊断 total_gap={} ===", rows.len());
    for (class, n) in &stats {
        eprintln!("  {class}: {n}");
    }
    eprintln!("→ {}", tsv.display());
    super::tests_query::seed_copy_cleanup(&db);
}
