//! 整句评测扩充集（`assets/eval/sentences_ext.tsv`）的解析与守护。
//!
//! 语料由生成器构建（只用 AI 合成语料，固定随机种子，幂等；
//! `--check` 比对仓库文件与重新生成结果）。
//!
//! 每句带 note：`src=<来源文件>;heat=<cold|warm|hot>;poly=<字:音,…|->`。
//! **冷热必须分开报告**：这些语料此前已并入种子 bigram——冷桶（相邻词对全未命中）
//! 看纯算法能力，热桶（全命中）看学习后表现，合成一个数字会掩盖两者差异。

/// 扩充集路径（相对 crate 根，测试期从文件系统读）。
pub(crate) const EXT_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/assets/eval/sentences_ext.tsv");

/// 约定类目（与生成器 SOURCES 一致）。
pub(crate) const CATEGORIES: &[&str] = &[
    "口语对话",
    "职场对话",
    "同音歧义",
    "长复合句",
    "网络风格",
    "其它合成",
];

/// 行数守护范围（设计配额 6154）。
pub(crate) const MIN_ROWS: usize = 6000;
pub(crate) const MAX_ROWS: usize = 6500;

/// 冷热桶（note 的 heat 字段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Heat {
    Cold,
    Warm,
    Hot,
}

impl Heat {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Heat::Cold => "cold",
            Heat::Warm => "warm",
            Heat::Hot => "hot",
        }
    }

    /// 从 note 解析 heat（`…;heat=cold;…`）；无或非法返回 None。
    pub(crate) fn parse(note: &str) -> Option<Heat> {
        note.split(';').find_map(|f| match f.strip_prefix("heat=") {
            Some("cold") => Some(Heat::Cold),
            Some("warm") => Some(Heat::Warm),
            Some("hot") => Some(Heat::Hot),
            _ => None,
        })
    }
}

/// 一行评测样本（core 与 ext 共用；core 的 note 为空）。
///
/// `alts` = 可接受替代读法（第 5 列，`|` 分隔，`-`/空 = 无）。口径：
/// **合理的歧义完全允许**——符合语法、有意义的读法不是
/// 错误，只是不如期望句贴合语境。`alts` 只影响「可接受 Top1」指标，
/// 严格 Top1（命中期望句）保持不变以维持历史可比性。
pub(crate) struct Row {
    pub category: String,
    pub input: String,
    pub expected: String,
    pub note: String,
    pub alts: Vec<String>,
}

/// 解析 TSV（`#` 开头注释与空行跳过；列 category/input/expected/note?/alts?）。
///
/// 第 4 列 note 在 core 语料里没有，用 `-` 占位即可写第 5 列 alts。
pub(crate) fn parse_tsv(text: &str) -> Vec<Row> {
    let mut out = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert!(
            cols.len() >= 3,
            "语料第 {} 行列数不足（需 category/input/expected）: {:?}",
            lineno + 1,
            line
        );
        let alts: Vec<String> = cols
            .get(4)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && *s != "-")
            .map(|s| s.split('|').map(|a| a.to_string()).collect())
            .unwrap_or_default();
        out.push(Row {
            category: cols[0].to_string(),
            input: cols[1].to_string(),
            expected: cols[2].to_string(),
            note: cols.get(3).copied().unwrap_or("").to_string(),
            alts,
        });
    }
    out
}

/// 该行是否可接受（期望句或任一替代读法）——`alts` 口径的唯一判定入口。
pub(crate) fn is_acceptable(row: &Row, text: &str) -> bool {
    text == row.expected || row.alts.iter().any(|a| a == text)
}

/// 长度桶（按期望句字数现算，不依赖标注）：短 3-6 / 中 7-10 / 长 11-16。
pub(crate) fn length_bucket(expected: &str) -> &'static str {
    match expected.chars().count() {
        0..=6 => "短(3-6)",
        7..=10 => "中(7-10)",
        _ => "长(11-16)",
    }
}

fn is_lower_ascii(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn is_han(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// 扩充集结构与零重叠守护。返回违规描述（空 = 通过）。
/// `others` = 其它评测集的期望文本（core、G1）——扩充集不得与之重叠。
pub(crate) fn check_ext(text: &str, others: &[&str]) -> Vec<String> {
    let rows = parse_tsv(text);
    let mut bad = Vec::new();
    if !(MIN_ROWS..=MAX_ROWS).contains(&rows.len()) {
        bad.push(format!(
            "行数 {} 不在 {}..={}",
            rows.len(),
            MIN_ROWS,
            MAX_ROWS
        ));
    }
    let mut seen_input = std::collections::HashSet::new();
    let mut seen_text = std::collections::HashSet::new();
    for (i, r) in rows.iter().enumerate() {
        let at = format!("第 {} 条「{}」", i + 1, r.expected);
        if !CATEGORIES.contains(&r.category.as_str()) {
            bad.push(format!("{at}：类目非法 {}", r.category));
        }
        if !is_lower_ascii(&r.input) {
            bad.push(format!("{at}：input 须为纯小写字母，实得 {:?}", r.input));
        }
        let n = r.expected.chars().count();
        if !is_han(&r.expected) || !(3..=16).contains(&n) {
            bad.push(format!(
                "{at}：expected 须为 3..=16 个汉字，实得 {:?}",
                r.expected
            ));
        }
        let mut fields = r.note.split(';');
        let src_ok = fields
            .next()
            .map(|f| f.starts_with("src=") && f.len() > 4)
            .unwrap_or(false);
        let heat_ok = Heat::parse(&r.note).is_some();
        let poly_ok = r.note.contains(";poly=");
        if !(src_ok && heat_ok && poly_ok) {
            bad.push(format!("{at}：note 格式非法 {:?}", r.note));
        }
        if !seen_input.insert(r.input.as_str()) {
            bad.push(format!("{at}：input 重复 {}", r.input));
        }
        if !seen_text.insert(r.expected.as_str()) {
            bad.push(format!("{at}：expected 重复"));
        }
        if others.contains(&r.expected.as_str()) {
            bad.push(format!("{at}：与其它评测集重叠"));
        }
        // 替代读法（可选第 5 列）：不得与期望句重复、不得空项（口径见 Row）。
        let mut seen_alt = std::collections::HashSet::new();
        for alt in &r.alts {
            if alt.is_empty() || !is_han(alt) {
                bad.push(format!("{at}：替代读法非法 {:?}", alt));
            }
            if alt == &r.expected {
                bad.push(format!("{at}：替代读法与期望句相同"));
            }
            if !seen_alt.insert(alt.as_str()) {
                bad.push(format!("{at}：替代读法重复 {:?}", alt));
            }
        }
    }
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext_text() -> String {
        std::fs::read_to_string(EXT_PATH)
            .unwrap_or_else(|e| panic!("扩充集读取失败 {}: {}", EXT_PATH, e))
    }

    /// core（sentences.tsv）与 G1（green_homophone.tsv）的期望文本。
    fn other_expected() -> Vec<String> {
        let mut out = Vec::new();
        for (path, col) in [
            (
                concat!(env!("CARGO_MANIFEST_DIR"), "/assets/eval/sentences.tsv"),
                2usize,
            ),
            (
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/assets/eval/green_homophone.tsv"
                ),
                2usize,
            ),
        ] {
            let text = std::fs::read_to_string(path).expect("read eval tsv");
            for line in text.lines() {
                if line.starts_with('#') || line.trim().is_empty() {
                    continue;
                }
                let cols: Vec<&str> = line.split('\t').collect();
                if let Some(t) = cols.get(col) {
                    out.push(t.to_string());
                }
            }
        }
        out
    }

    #[test]
    fn test_ext_passes_guards() {
        let text = ext_text();
        let others = other_expected();
        let refs: Vec<&str> = others.iter().map(|s| s.as_str()).collect();
        let bad = check_ext(&text, &refs);
        assert!(
            bad.is_empty(),
            "扩充集守护未通过（共 {} 条违规）：\n{}",
            bad.len(),
            bad.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
        );
    }

    #[test]
    fn test_check_ext_reports_each_violation() {
        // 序号 → 字母串（26 进制，纯小写、唯一）/ 汉字串（四位 + 丁，纯汉字、唯一）。
        fn letters(i: usize) -> String {
            let c = |x: usize| (b'a' + (x % 26) as u8) as char;
            format!("{}{}{}q", c(i), c(i / 26), c(i / 676))
        }
        fn han(i: usize) -> String {
            const D: [&str; 10] = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"];
            format!(
                "{}{}{}{}丁",
                D[i / 1000 % 10],
                D[i / 100 % 10],
                D[i / 10 % 10],
                D[i % 10]
            )
        }
        const GOOD: &str =
            "口语对话\tnihaoa\t你好啊\tsrc=daily_chat_sentences.txt;heat=cold;poly=-";
        // 合法基线（good + 填充到行数下限）之后追加一条坏行。
        let build = |extra: &str| -> String {
            let mut lines = vec![GOOD.to_string(), extra.to_string()];
            for i in 0..MIN_ROWS {
                lines.push(format!(
                    "口语对话\t{}\t{}\tsrc=a.txt;heat=warm;poly=-",
                    letters(i),
                    han(i)
                ));
            }
            lines.join("\n")
        };
        // 基线本身零违规（否则下面的断言没有判别力）。
        assert!(check_ext(&build(""), &[]).is_empty(), "基线应合法");

        let expects = |extra: &str, needle: &str| {
            let bad = check_ext(&build(extra), &[]);
            assert!(
                bad.iter().any(|b| b.contains(needle)),
                "应报出「{needle}」，实得：{bad:?}"
            );
        };
        expects(
            "口语对话\tnihaoa\t你好呀\tsrc=a.txt;heat=cold;poly=-",
            "input 重复",
        );
        expects(
            "口语对话\tnihaob\t你好啊\tsrc=a.txt;heat=cold;poly=-",
            "expected 重复",
        );
        expects(
            "未知类目\tnihaob\t你好呀\tsrc=a.txt;heat=cold;poly=-",
            "类目非法",
        );
        expects(
            "口语对话\tNiHao\t你好呀\tsrc=a.txt;heat=cold;poly=-",
            "纯小写字母",
        );
        expects(
            "口语对话\tnihao1\t你好呀\tsrc=a.txt;heat=cold;poly=-",
            "纯小写字母",
        );
        expects(
            "口语对话\tnihao\t你a好\tsrc=a.txt;heat=cold;poly=-",
            "个汉字",
        );
        expects(
            "口语对话\tnihao\t你好\tsrc=a.txt;heat=cold;poly=-",
            "个汉字",
        );
        expects(
            "口语对话\tnihao\t你好呀\tsrc=a.txt;heat=lukewarm;poly=-",
            "note 格式非法",
        );
        expects(
            "口语对话\tnihao\t你好呀\t-src=a.txt;heat=cold;poly=-",
            "note 格式非法",
        );
        expects(
            "口语对话\tnihao\t你好呀\tsrc=a.txt;heat=cold",
            "note 格式非法",
        );
        // 替代读法（第 5 列）口径守护：不得为空项/非汉字/等于期望句/重复。
        expects(
            "口语对话\tnihaoc\t你好呀\tsrc=a.txt;heat=cold;poly=-\t好的呀|",
            "替代读法非法",
        );
        expects(
            "口语对话\tnihaoc\t你好呀\tsrc=a.txt;heat=cold;poly=-\t好a呀",
            "替代读法非法",
        );
        expects(
            "口语对话\tnihaoc\t你好呀\tsrc=a.txt;heat=cold;poly=-\t你好呀",
            "替代读法与期望句相同",
        );
        expects(
            "口语对话\tnihaoc\t你好呀\tsrc=a.txt;heat=cold;poly=-\t好的呀|好的呀",
            "替代读法重复",
        );
        // 与其它评测集重叠
        let bad = check_ext(&build(""), &["你好啊"]);
        assert!(
            bad.iter().any(|b| b.contains("与其它评测集重叠")),
            "{bad:?}"
        );
        // 行数不足
        let bad = check_ext(GOOD, &[]);
        assert!(bad.iter().any(|b| b.contains("行数")), "{bad:?}");
    }

    #[test]
    fn test_heat_and_length_helpers() {
        assert_eq!(Heat::parse("src=a.txt;heat=hot;poly=-"), Some(Heat::Hot));
        assert_eq!(Heat::parse("src=a.txt;heat=warm;poly=-"), Some(Heat::Warm));
        assert_eq!(Heat::parse("src=a.txt;heat=cold;poly=-"), Some(Heat::Cold));
        assert_eq!(Heat::parse("src=a.txt;heat=x;poly=-"), None);
        assert_eq!(Heat::parse(""), None);
        assert_eq!(length_bucket("你好啊"), "短(3-6)");
        assert_eq!(length_bucket("一二三四五六七"), "中(7-10)");
        assert_eq!(length_bucket("一二三四五六七八九十一"), "长(11-16)");
    }

    /// 替代读法列（第 5 列）：解析 + 「可接受」判定。
    /// core 行用 `-` 占位 note，ext 行填完整 note——两种形态都要能读。
    #[test]
    fn test_parse_alts_and_acceptance() {
        let text = "\
口语\tzheshimeiwentide\t这事没问题的\t-\t这是没问题的
口语对话\tnihaoa\t你好啊\tsrc=a.txt;heat=cold;poly=-\t-
口语\tmeishuile\t没谁了\t\t没水了|没睡了
";
        let rows = parse_tsv(text);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].alts, vec!["这是没问题的"]);
        assert_eq!(rows[0].note, "-", "note 占位不影响解析");
        assert!(rows[1].alts.is_empty(), "`-` 视为无替代读法");
        assert_eq!(rows[2].alts, vec!["没水了", "没睡了"]);
        assert!(rows[2].note.is_empty());

        // 判定：期望句与替代读法都可接受，其余不接受。
        assert!(is_acceptable(&rows[0], "这事没问题的"));
        assert!(is_acceptable(&rows[0], "这是没问题的"));
        assert!(!is_acceptable(&rows[0], "这是没问题"));
        assert!(!is_acceptable(&rows[1], "你好呀"), "无 alts 时不额外放宽");
        assert!(is_acceptable(&rows[2], "没睡了"));
    }
}
