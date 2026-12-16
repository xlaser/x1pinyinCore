//! 符号/表情面板目录：把引擎里的表情表与符号表按**显式分组**
//! 导出给前端面板（Windows 面板生成 `palette_catalog.inc`；后续 mac 面板同源）。
//!
//! 为什么需要它：`/emoj`（496 条）与 `/fh`（374 条）原本都是扁平候选表，
//! 分组只存在于源码注释里；微软拼音式面板需要「分类 → 分组 → 条目」的
//! 运行时数据。分组边界定义在 `quickcmds::EMOJI_GROUPS` 与
//! `symbols::SYMBOL_GROUPS`（含总数守护测试），本模块负责把它们拼成
//! 前端可消费的目录，并生成 C++ 头文件（`.inc`）。
//!
//! 生成物进仓库（`palette_catalog.inc`），由
//! `test_palette_catalog_inc_is_up_to_date` 守护：改了表情/符号表或分组后
//! 跑
//! `cargo run -p x1core --release --bin symbol_catalog_dump > palette_catalog.inc`
//! 并随提交更新，否则测试红。
//!
//! 纯本地静态数据，零网络；分类只是**显示层**结构，不新增斜杠触发词。

use crate::quickcmds::{emoji_groups, EMOJI_GROUPS};
use crate::symbols::{symbol_groups, SYMBOL_GROUPS};

/// 面板一级分类（当前两个：表情 / 符号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Emoji,
    Symbol,
}

impl Tab {
    /// 面板一级分类名（标签文字）。
    pub fn name(self) -> &'static str {
        match self {
            Tab::Emoji => "表情",
            Tab::Symbol => "符号",
        }
    }

    /// 一级分类的拼音别名（面板过滤：输入 `fuhao` 直接跳到符号页）。
    pub fn alias(self) -> &'static str {
        match self {
            Tab::Emoji => "biaoqing",
            Tab::Symbol => "fuhao",
        }
    }

    /// 该分类下的分组。
    pub fn groups(self) -> Vec<CatalogGroup> {
        match self {
            Tab::Emoji => emoji_groups()
                .into_iter()
                .map(|(name, alias, items)| CatalogGroup {
                    name,
                    alias,
                    items: items
                        .iter()
                        .map(|e| CatalogItem {
                            text: e.ch,
                            keywords: e.kw,
                        })
                        .collect(),
                })
                .collect(),
            Tab::Symbol => symbol_groups()
                .into_iter()
                .map(|(name, alias, items)| CatalogGroup {
                    name,
                    alias,
                    items: items
                        .iter()
                        .map(|s| CatalogItem {
                            text: s,
                            keywords: &[],
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// 一条面板条目：显示文本 + 拼音关键字（空 = 只能靠分组别名命中）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogItem {
    pub text: &'static str,
    pub keywords: &'static [&'static str],
}

/// 一个面板分组（名称 / 拼音别名 / 条目）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogGroup {
    pub name: &'static str,
    pub alias: &'static str,
    pub items: Vec<CatalogItem>,
}

/// 全部分组（顺序即面板展示顺序）。
pub fn tabs() -> Vec<(Tab, Vec<CatalogGroup>)> {
    vec![
        (Tab::Emoji, Tab::Emoji.groups()),
        (Tab::Symbol, Tab::Symbol.groups()),
    ]
}

// ===========================================================================
// C++ 头文件生成（Windows 面板编译期数据）
// ===========================================================================

/// UTF-16 全量转义成 C++ 宽字符串字面量内容（不含 `L"..."` 外壳）。
///
/// **每个** UTF-16 码元都写成 `\xNNNN`：`\x` 在 C++ 里贪婪吃十六进制位，
/// 只转义非 ASCII 不够（相邻 ASCII 字母会被吞进上一个转义）。全转义后
/// 每一项都以反斜杠开头，天然安全。
fn escape_wide(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 6);
    for u in s.encode_utf16() {
        out.push_str(&format!("\\x{u:04X}"));
    }
    out
}

/// 拼音别名/关键字（纯 ASCII 小写字母）直接输出；含其它字符时退回全转义。
fn quote_ascii(s: &str) -> String {
    if s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        format!("L\"{s}\"")
    } else {
        format!("L\"{}\"", escape_wide(s))
    }
}

/// 生成 `palette_catalog.inc` 的完整内容。
///
/// 结构（struct 定义在面板侧头文件）：
/// ```cpp
/// struct CatalogItem { const wchar_t* text; int kwStart; int kwCount; };
/// struct CatalogGroup { const wchar_t* name; const wchar_t* alias;
///                       const CatalogItem* items; int count; };
/// struct CatalogTab { const wchar_t* name; const wchar_t* alias;
///                     const wchar_t* const* keywords; int kwCount;
///                     const CatalogGroup* groups; int groupCount; };
/// ```
pub fn cpp_header() -> String {
    let mut out = String::new();
    out.push_str("// 生成文件，不要手改。来源：x1core/src/{quickcmds,emoji_table,symbols}.rs\n");
    out.push_str("// 重新生成：cargo run -p x1core --release --bin symbol_catalog_dump > palette_catalog.inc\n");
    out.push_str("// 守护测试：cargo test -p x1core palette_catalog_inc\n");
    out.push_str("// UTF-16 全转义（源码不内联非 ASCII 数据，避免编码差异）。\n\n");

    // 每个 tab：关键词扁平数组 + 条目数组 + 分组数组。
    let tabs: Vec<(Tab, Vec<CatalogGroup>)> = tabs();
    let mut tab_arrays = String::new();
    for (tab, groups) in &tabs {
        let prefix = match tab {
            Tab::Emoji => "Emoji",
            Tab::Symbol => "Symbol",
        };
        // 关键词扁平数组（emoji 逐条关键字；symbol 为空）。
        let mut kws: Vec<&'static str> = Vec::new();
        let mut items_lit = String::new();
        let mut group_lit = String::new();
        let mut item_index = 0usize;
        for g in groups {
            let start_idx = item_index;
            for it in &g.items {
                let kw_start = kws.len();
                for k in it.keywords {
                    kws.push(k);
                }
                items_lit.push_str(&format!(
                    "    {{ L\"{}\", {}, {} }},\n",
                    escape_wide(it.text),
                    kw_start,
                    it.keywords.len()
                ));
                item_index += 1;
            }
            group_lit.push_str(&format!(
                "    {{ L\"{}\", {}, k{prefix}Items + {}, {} }},\n",
                escape_wide(g.name),
                quote_ascii(g.alias),
                start_idx,
                g.items.len()
            ));
        }
        tab_arrays.push_str(&format!("// ── {prefix}：关键词 / 条目 / 分组 ──\n"));
        if kws.is_empty() {
            tab_arrays.push_str(&format!(
                "static const wchar_t* const k{prefix}Kw[] = {{ nullptr }};  // 无逐条关键字\n"
            ));
        } else {
            tab_arrays.push_str(&format!("static const wchar_t* const k{prefix}Kw[] = {{\n"));
            for k in &kws {
                tab_arrays.push_str(&format!("    {},\n", quote_ascii(k)));
            }
            tab_arrays.push_str("};\n");
        }
        tab_arrays.push_str(&format!(
            "static const CatalogItem k{prefix}Items[] = {{\n{items_lit}}};\n"
        ));
        tab_arrays.push_str(&format!(
            "static const CatalogGroup k{prefix}Groups[] = {{\n{group_lit}}};\n\n"
        ));
    }
    out.push_str(&tab_arrays);

    // tab 表
    out.push_str("static const CatalogTab kCatalogTabs[] = {\n");
    for (tab, groups) in &tabs {
        let prefix = match tab {
            Tab::Emoji => "Emoji",
            Tab::Symbol => "Symbol",
        };
        out.push_str(&format!(
            "    {{ L\"{}\", {}, k{prefix}Kw, {}, k{prefix}Groups, {} }},\n",
            escape_wide(tab.name()),
            quote_ascii(tab.alias()),
            if matches!(tab, Tab::Symbol) {
                0
            } else {
                count_keywords(groups)
            },
            groups.len()
        ));
    }
    out.push_str("};\n");
    out.push_str("static const int kCatalogTabCount = 2;\n");
    out
}

fn count_keywords(groups: &[CatalogGroup]) -> usize {
    groups
        .iter()
        .map(|g| g.items.iter().map(|i| i.keywords.len()).sum::<usize>())
        .sum()
}

// 分组常量表被 bin / 测试消费；这里避免 dead_code 警告。
#[allow(dead_code)]
fn _group_counts_guard() -> (usize, usize) {
    (EMOJI_GROUPS.len(), SYMBOL_GROUPS.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成物必须与仓库里的 `.inc` 逐字节一致（改了表/分组忘记重新生成 = 红）。
    /// 行尾按仓库 autocrlf 统一成 LF 再比（Windows checkout 可能是 CRLF）。
    #[test]
    fn test_palette_catalog_inc_is_up_to_date() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../x1tsf/palette_catalog.inc");
        let Ok(on_disk) = std::fs::read_to_string(path) else {
            eprintln!("跳过：宿主生成物 palette_catalog.inc 不在本仓库中");
            return;
        };
        let on_disk = on_disk.replace("\r\n", "\n");
        assert_eq!(
            on_disk,
            cpp_header(),
            "palette_catalog.inc 已过期：跑 \
             `cargo run -p x1core --release --bin symbol_catalog_dump > palette_catalog.inc`"
        );
    }

    #[test]
    fn test_catalog_tabs_have_items_and_unique_aliases() {
        let tabs = tabs();
        assert_eq!(tabs.len(), 2);
        for (tab, groups) in &tabs {
            assert!(!groups.is_empty(), "{} 分类必须有分组", tab.name());
            let mut aliases = std::collections::HashSet::new();
            for g in groups {
                assert!(!g.items.is_empty(), "分组 {} 不能为空", g.name);
                assert!(aliases.insert(g.alias), "分组别名重复: {}", g.alias);
            }
        }
        // 总数与扁平表一致（与 quickcmds/symbols 的守护测试同口径）
        let emoji: usize = tabs[0].1.iter().map(|g| g.items.len()).sum();
        let symbol: usize = tabs[1].1.iter().map(|g| g.items.len()).sum();
        assert_eq!(emoji, crate::quickcmds::EMOJ_TABLE.len());
        assert_eq!(symbol, 374);
    }
}
