//! 可泛化组词规则表读取。
//!
//! 两张侧表随种子分发、随 `x1dict_content_hash` 第十五部分同步：
//! - `x1pattern(name, seq, comp, bonus, enabled, note)`：每条规则一行，`seq` 是
//!   `一 | {v,a} | 就` 这种元素序列；
//! - `x1pattern_set(set_name, word)`：命名词表（数词、量词）。
//!
//! 老库缺表 → 返回空，零行为变化。热路径不查 SQL：`GrammarModel::load` 一次读进内存。

use super::Storage;
use alloc::string::String;
use alloc::vec::Vec;
use std::collections::{HashMap, HashSet};

/// 一条规则（未编译）。
pub(crate) struct PatternRow {
    pub name: String,
    pub seq: String,
    pub comp: i32,
    pub bonus: i32,
    pub enabled: bool,
}

fn table_exists(conn: &rusqlite::Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

impl Storage {
    pub(crate) fn load_patterns(&self) -> rusqlite::Result<Vec<PatternRow>> {
        let conn = self.conn();
        if !table_exists(conn, "x1pattern") {
            return Ok(Vec::new());
        }
        let mut stmt =
            conn.prepare("SELECT name, seq, comp, bonus, enabled FROM x1pattern ORDER BY name")?;
        let rows = stmt.query_map([], |r| {
            Ok(PatternRow {
                name: r.get(0)?,
                seq: r.get(1)?,
                comp: r.get::<_, i64>(2)? as i32,
                bonus: r.get::<_, i64>(3)? as i32,
                enabled: r.get::<_, i64>(4)? != 0,
            })
        })?;
        rows.collect()
    }

    pub(crate) fn load_pattern_sets(&self) -> rusqlite::Result<HashMap<String, HashSet<String>>> {
        let conn = self.conn();
        let mut out: HashMap<String, HashSet<String>> = HashMap::new();
        if !table_exists(conn, "x1pattern_set") {
            return Ok(out);
        }
        let mut stmt = conn.prepare("SELECT set_name, word FROM x1pattern_set")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            out.entry(r.get::<_, String>(0)?)
                .or_default()
                .insert(r.get(1)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_missing_tables_load_empty() {
        // 老库没有这两张表：必须返回空而不是报错（缺表 → 空规则集，零行为变化）
        let storage = Storage::open_memory().expect("open memory");
        assert!(storage.load_patterns().unwrap().is_empty());
        assert!(storage.load_pattern_sets().unwrap().is_empty());
    }

    #[test]
    fn test_roundtrip() {
        let storage = Storage::open_memory().expect("open memory");
        storage.ensure_grammar_tables().expect("ensure");
        {
            let conn = storage.conn();
            conn.execute(
                "INSERT INTO x1pattern(name, comp, bonus, enabled, seq) VALUES ('r1', 7, 4, 1, '一 | {v,a} | 就')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO x1pattern_set(set_name, word) VALUES ('numeral', '一')",
                [],
            )
            .unwrap();
        }
        let rows = storage.load_patterns().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].comp, rows[0].bonus, rows[0].enabled), (7, 4, true));
        assert_eq!(rows[0].seq, "一 | {v,a} | 就");
        let sets = storage.load_pattern_sets().unwrap();
        assert!(sets["numeral"].contains("一"));
    }
}
