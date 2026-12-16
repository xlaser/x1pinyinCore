//! 完整读音：用户词库里存的读音必须是文本的完整全拼。
//!
//! 按 Shift+数字自学习固化的绿词必须保留完整拼音，不能沿用输入时可能混有简拼的编码；
//! 若确实需要不完整、不规范的拼音编码，可以使用自定义短语方式。
//!
//! 背景：混合简拼输入（`junzixiey`）打出的绿词，引擎给候选带的读音是按键串的切分
//! （`jun zi xie y`）。提交入口曾把它原样当读音用——固化进 `user_words`、绿词记忆、
//! 拆词学习、同音竞争统计拿到的都是这个串。后果：全拼 `junzixieyi` 打不出自己固化的
//! 词；部署合并时这类行被当作坏数据清掉（本机实测丢过 7 个词）。旧守卫
//! `user_word_pinyin_matches` 只数「字数 == 节数」，不验每一节是不是合法音节。
//!
//! 规则：
//! - 读音已是完整全拼 → 一个字都不动（硬拼的「美貌斌」仍记 `mei mao bin`）；
//! - 含简拼段 → **用户敲进去的全拼段原样保留**，简拼段按词库读音补全；
//! - 补不出来（键串与文本对不上）→ 原值返回，由写入端拒绝。
//!
//! 不完整编码到词的直达仍由输入习惯映射（`input_mappings`，key = 原始按键串）承担，
//! 与这里的读音是两回事：读音回答「这个词怎么念」，映射回答「这串键你选过什么」。
//!
//! 范围：纯汉字文本（CJK 基本区，一汉字一音节）。含数字/字母的混合文本没有
//! 「完整拼音」的定义，不处理（保持调用方原值）。双拼模式下候选读音已是全拼，不走
//! 这里的补全（见 `Engine::full_reading`）。

use crate::dict::Dict;
use crate::pinyin::{is_valid_syllable_pub, VALID_SYLLABLES};

/// 双字母声母：简拼里明确代表 zh / ch / sh 三个声母。
const SHENGMU: [&str; 3] = ["zh", "ch", "sh"];

/// 最长合法音节的字母数（zhuang / chuang / shuang）。
const MAX_SYLLABLE_LEN: usize = 6;

/// 纯汉字文本（CJK 基本区）——「一汉字一音节」不变量的适用范围。
pub(crate) fn is_pure_hanzi(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| matches!(c as u32, 0x4E00..=0x9FFF))
}

/// 读音是否已是完整规范的全拼：纯汉字文本要求节数 == 字数，且每个音节都是该字
/// 在词库里的真实读音——在静态音节表 [`VALID_SYLLABLES`] 里，或者词库里确有
/// 「这个字读这个音」的词条（罕见音节 dia / biang 等不在静态表里，但词库有这类字；
/// 以词库为准，这类字固化不会失败）。
/// 非纯汉字文本不适用，恒为 true。
pub(crate) fn is_full_reading(dict: &Dict, text: &str, pinyin: &str) -> bool {
    if !is_pure_hanzi(text) {
        return true;
    }
    let syllables: Vec<&str> = pinyin.split_whitespace().collect();
    if syllables.is_empty() || syllables.len() != text.chars().count() {
        return false;
    }
    text.chars()
        .zip(syllables)
        .all(|(c, syl)| is_valid_syllable_pub(syl) || dict.find_freq(syl, &c.to_string()).is_some())
}

/// 把可能含简拼段的读音补成完整全拼。`pinyin` 既是待补的读音，也是键串的来源
/// （取其中的字母；用户敲的全拼段 = 合法音节段，天然成为锚点）。
///
/// 已完整或补不出来时原值返回（调用方用 [`is_full_reading`] 判断成没成）。
///
/// 推导出的读音若含静态表外的音节，只要词库里确有「该字读该音」就算完整（同上）。
pub(crate) fn complete_reading(dict: &Dict, text: &str, pinyin: &str) -> String {
    if is_full_reading(dict, text, pinyin) {
        return pinyin.to_string();
    }
    let keys: Vec<u8> = pinyin
        .bytes()
        .filter(|b| b.is_ascii_alphabetic())
        .map(|b| b.to_ascii_lowercase())
        .collect();
    let chars: Vec<char> = text.chars().collect();
    match derive(dict, &keys, &chars) {
        Some(syllables) => syllables.join(" "),
        None => pinyin.to_string(),
    }
}

/// 一个可行方案：把文本切成若干段（每段一个词库词或一个单字），并给出读音。
#[derive(Clone)]
struct Plan {
    /// 段数（越少 = 成词证据越强：4 字词 > 2+2 字 > 逐字）。
    segs: usize,
    /// 各段读音在词库里的频率之和（段数相同时的次序依据）。
    freq_sum: u64,
    /// 这一段之后的完整读音（空格分隔）。
    reading: String,
}

/// 严格更优才替换——平局取先枚举到的（枚举顺序确定，结果就确定）。
fn better(a: &Plan, b: &Plan) -> bool {
    a.segs < b.segs || (a.segs == b.segs && a.freq_sum > b.freq_sum)
}

/// 从 `pos` 起可能的键段长度，长在前：完整音节 → 双字母声母 → 单字母。
/// 同长时完整音节排在声母前面（二者互斥：zh / ch / sh 都不是合法音节）。
fn key_token_lens(keys: &[u8], pos: usize) -> Vec<usize> {
    let rest = &keys[pos..];
    let mut lens = Vec::new();
    if rest.is_empty() {
        return lens; // 键串用完而字没对完（字数≠节数的错位形态）：无键段可配
    }
    for len in (2..=MAX_SYLLABLE_LEN.min(rest.len())).rev() {
        if std::str::from_utf8(&rest[..len]).is_ok_and(is_valid_syllable_pub) {
            lens.push(len);
        }
    }
    if rest.len() >= 2 && SHENGMU.iter().any(|s| s.as_bytes() == &rest[..2]) {
        lens.push(2);
    }
    lens.push(1);
    lens
}

/// 词库词的读音序列能否与 `pos` 起的键串逐音节对上（一音节一键段）。返回消费后的
/// 位置。每个音节依次试三种键段：完整音节 / 双字母声母 / 首字母。
fn match_syllables(keys: &[u8], mut pos: usize, syllables: &[&str]) -> Option<usize> {
    for syl in syllables {
        let rest = &keys[pos..];
        let sb = syl.as_bytes();
        if sb.len() >= 2 && rest.starts_with(sb) {
            pos += sb.len();
            continue;
        }
        if sb.len() >= 2
            && rest.len() >= 2
            && sb[..2] == rest[..2]
            && SHENGMU.iter().any(|s| s.as_bytes() == &sb[..2])
        {
            pos += 2;
            continue;
        }
        if rest.first() == sb.first() {
            pos += 1;
            continue;
        }
        return None;
    }
    Some(pos)
}

/// 单字 `c` 在键段 `key` 下的读音与频率。
///
/// 完整音节键段：读音必须就是它。简拼键段：先看该字的主读音对不对得上（多数情形一次
/// 查找解决）；对不上才枚举同声母的音节（多音字：`ch` → 重 chong），取频率最高的。
fn char_reading(dict: &Dict, c: char, key: &[u8]) -> Option<(String, u64)> {
    let text = c.to_string();
    let key = std::str::from_utf8(key).ok()?;
    if key.len() >= 2 && is_valid_syllable_pub(key) {
        return dict
            .find_freq(key, &text)
            .map(|f| (key.to_string(), f as u64));
    }
    if let Some(primary) = dict.find_pinyin_fast(&text) {
        if primary.starts_with(key) {
            if let Some(f) = dict.find_freq(&primary, &text) {
                return Some((primary, f as u64));
            }
        }
    }
    let mut best: Option<(String, u64)> = None;
    for syl in VALID_SYLLABLES.iter().filter(|s| s.starts_with(key)) {
        if let Some(f) = dict.find_freq(syl, &text) {
            if best.as_ref().is_none_or(|(_, bf)| f as u64 > *bf) {
                best = Some((syl.to_string(), f as u64));
            }
        }
    }
    best
}

/// 推导：把 `n` 个字的文本与键串逐段对齐，每段是「词库里以该读音成词的多字词」或
/// 「词库里有该读音的单字」，取成词证据最强的方案。状态 (第几个字, 键串位置) 记忆化。
fn solve(
    dict: &Dict,
    keys: &[u8],
    chars: &[char],
    memo: &mut std::collections::HashMap<(usize, usize), Option<Plan>>,
    i: usize,
    pos: usize,
) -> Option<Plan> {
    if i == chars.len() {
        return if pos == keys.len() {
            Some(Plan {
                segs: 0,
                freq_sum: 0,
                reading: String::new(),
            })
        } else {
            None
        };
    }
    if let Some(hit) = memo.get(&(i, pos)) {
        return hit.clone();
    }
    let mut best: Option<Plan> = None;
    let mut consider = |cand: Plan| {
        if best.as_ref().is_none_or(|b| better(&cand, b)) {
            best = Some(cand);
        }
    };

    // 词库词（长在前；单字词归下面的单字分支，那里才枚举多读音）
    for wl in (2..=4.min(chars.len() - i)).rev() {
        let word: String = chars[i..i + wl].iter().collect();
        let Some(py) = dict.find_pinyin_fast(&word) else {
            continue;
        };
        let syllables: Vec<&str> = py.split_whitespace().collect();
        if syllables.len() != wl {
            continue;
        }
        // 只采用读音完整的词条：同词若挂着带简拼段的行（部署合并刚并进来、还没补全的
        //「君子协议|jun zi xie y」），不让它冒充读音——退到更短的词 / 单字去拼。
        if !syllables.iter().zip(&chars[i..i + wl]).all(|(syl, c)| {
            is_valid_syllable_pub(syl) || dict.find_freq(syl, &c.to_string()).is_some()
        }) {
            continue;
        }
        let Some(next) = match_syllables(keys, pos, &syllables) else {
            continue;
        };
        if let Some(sub) = solve(dict, keys, chars, memo, i + wl, next) {
            let freq = dict.find_freq(&py, &word).unwrap_or(0) as u64;
            consider(Plan {
                segs: sub.segs + 1,
                freq_sum: sub.freq_sum + freq,
                reading: if sub.reading.is_empty() {
                    py.clone()
                } else {
                    format!("{py} {}", sub.reading)
                },
            });
        }
    }

    // 单字（键段长在前）
    for len in key_token_lens(keys, pos) {
        let Some((syl, freq)) = char_reading(dict, chars[i], &keys[pos..pos + len]) else {
            continue;
        };
        if let Some(sub) = solve(dict, keys, chars, memo, i + 1, pos + len) {
            consider(Plan {
                segs: sub.segs + 1,
                freq_sum: sub.freq_sum + freq,
                reading: if sub.reading.is_empty() {
                    syl
                } else {
                    format!("{syl} {}", sub.reading)
                },
            });
        }
    }

    memo.insert((i, pos), best.clone());
    best
}

fn derive(dict: &Dict, keys: &[u8], chars: &[char]) -> Option<Vec<String>> {
    if chars.is_empty() || keys.is_empty() {
        return None;
    }
    let mut memo = std::collections::HashMap::new();
    let plan = solve(dict, keys, chars, &mut memo, 0, 0)?;
    if !is_full_reading(dict, &chars.iter().collect::<String>(), &plan.reading) {
        return None; // 词库里带着不合法读音的词条：宁可不补，不让它进用户词库
    }
    Some(plan.reading.split(' ').map(str::to_string).collect())
}
