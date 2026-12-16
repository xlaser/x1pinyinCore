//! 扩展词库 `extdict.db` 的存储层。
//!
//! 独立于 `dict.db`（升级时被种子整体替换）和 `user.db`（学习库，随学习层收集）——
//! 扩展词库两边的流程都不该碰到。本模块只管「存什么、怎么读」；合并成基底、排序、
//! 缓存在 `ext_cache.rs` 与 `engine/ext_dict.rs`。
//!
//! `ext_words.src_freq` 是导入文件里写的频率，**只为导出和展示**，不参与任何计算：
//! 合并基底里的频率一律按字频估。
//!
//! 读写约定（与 `Storage::user` / `user_mut` 同款）：会改库的方法一律 `&mut self`，
//! 只读的方法 `&self`——从借用上就能看出谁会写库。

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::{Path, PathBuf};

/// `extdict.db` 表结构的当前版本（记在 `ext_meta.schema_version`）。改表结构时 +1，
/// 并在 `ensure_version` 里写迁移。
pub const SCHEMA_VERSION: i64 = 1;

/// 自动分类的种类：用户词库满了挪出的词。
pub const AUTO_KIND_EVICTED: &str = "evicted";
/// 自动分类的种类：一键转存。
pub const AUTO_KIND_MIGRATED: &str = "migrated";

/// 建表语句。全部带 `IF NOT EXISTS`：`open` 每次打开都执行一遍（幂等）。这也意味着
/// 已有文件**不会**因为这里改了定义而跟着改表——存量库的结构变更只能走
/// `SCHEMA_VERSION` 迁移。
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ext_categories (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    version     INTEGER NOT NULL DEFAULT 1,
    auto_kind   TEXT,
    source_name TEXT,
    word_count  INTEGER NOT NULL DEFAULT 0,
    created_at  REAL NOT NULL,
    updated_at  REAL NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_ext_categories_auto_kind
    ON ext_categories(auto_kind) WHERE auto_kind IS NOT NULL;
CREATE TABLE IF NOT EXISTS ext_words (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    category_id INTEGER NOT NULL,
    simplified  TEXT NOT NULL,
    pinyin      TEXT NOT NULL,
    src_freq    INTEGER,
    created_at  REAL NOT NULL,
    UNIQUE(category_id, simplified, pinyin)
);
-- 分页按 id 升序 + OFFSET：排序键上必须有索引
CREATE INDEX IF NOT EXISTS idx_ext_words_cat_id ON ext_words(category_id, id);
CREATE TABLE IF NOT EXISTS ext_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
"#;

/// `ext_categories` 的列清单（`SELECT` 用）。`categories` / `category` / `find_auto` 三处
/// 共用；顺序必须与 `row_to_category` 里读列的下标一致——改这里就要改那里。
const CATEGORY_COLUMNS: &str = "id, name, enabled, version, auto_kind, source_name, word_count";

/// 搜索的判断条件（SQL 片段；搜索串绑在 `?2`）：词包含搜索串，或去掉空格的读音包含
/// 搜索串。**只写这一处**——算总数（`word_count_filtered`）和取当页（`words_page`）的
/// 两条语句都从它拼出来，两处必须永远一致，否则总条数和翻出来的条数对不上。
///
/// Rust 没有编译期字符串拼接（`concat!` 只吃字面量），所以用到它的语句在调用时用
/// `format!` 拼；拼出来的文本每次相同，`prepare_cached` 的语句缓存照样命中。
const FILTER_SQL: &str = "(simplified LIKE ?2 ESCAPE '\\'
                           OR REPLACE(pinyin, ' ', '') LIKE ?2 ESCAPE '\\')";

/// 一个分类（`ext_categories` 的一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtCategory {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    /// 内容版本：词条增删、清空时自增；改名、开关不自增。合并键的组成部分。
    pub version: i64,
    /// 系统自动建的分类的种类：`"evicted"`（用户词库满了挪出的词）、
    /// `"migrated"`（一键转存）。普通分类为 `None`。同一种类全库只能有一个。
    pub auto_kind: Option<String>,
    /// 最近一次导入的文件名，仅展示。
    pub source_name: Option<String>,
    /// 词条数（冗余计数，写路径维护，仅展示）。
    pub word_count: i64,
}

/// 一个词条（`ext_words` 的一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtWord {
    pub id: i64,
    pub simplified: String,
    /// 空格分隔的完整全拼。
    pub pinyin: String,
    /// 导入文件里写的频率；文件里没有则为空。
    pub src_freq: Option<i64>,
}

/// `extdict.db` 的路径：系统词库文件的同目录。
pub fn ext_db_path(dict_db: &Path) -> PathBuf {
    dict_db.with_file_name("extdict.db")
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// 带说明文字的错误（存储层内部与引擎层共用）。本层不另立错误类型，借一个现成的
/// `rusqlite::Error` 变体带回一句人话；选它是因为 `to_string()` 就是这句话本身，
/// 不带别的前缀。
pub fn ext_error(msg: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(msg.into())))
}

fn err(msg: String) -> rusqlite::Error {
    ext_error(msg)
}

/// 扩展词库的一个连接。
pub struct ExtDictStore {
    conn: Connection,
}

impl ExtDictStore {
    /// 建连接 + 忙等 3 秒（三个进程可能同时打开这个库：输入法进程读签名、管理器写、
    /// 重算子进程读；与 Storage::open_raw 同标准）。打开标志由调用方给：两种读写打开
    /// 都从这里走，只读打开见 `open_readonly`。
    fn connect(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
        let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(std::time::Duration::from_millis(3000))?;
        Ok(conn)
    }

    /// 打开；文件不存在则建库建表。写入用。
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let mut s = Self {
            conn: Self::connect(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            )?,
        };
        s.ensure_version()?;
        Ok(s)
    }

    /// 文件不存在 → `Ok(None)`（没有扩展词库，零开销，也不建文件）。
    /// 引擎启动时读签名用：不建表、不写。
    ///
    /// 打开时不带建库标志：`exists()` 之后文件恰好被删（卸载清数据时输入法正好启动），
    /// 打开就报错，而不是建出一个空库——「不建文件」无条件成立。
    pub fn open_existing(path: &Path) -> rusqlite::Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(Self {
            conn: Self::connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
        }))
    }

    /// 只读打开（构建子进程用）：不建文件、不建表、不写。
    pub fn open_readonly(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_millis(3000))?;
        Ok(Self { conn })
    }

    /// 版本闸 + 建表。顺序固定为「先过闸，再动文件」：
    ///
    /// 1. 文件里记的结构版本与程序的不一致 → 拒绝（不自动降级、不动数据）。闸门排在
    ///    建表之前：结构更新的文件若先被本程序的旧表定义 `CREATE ... IF NOT EXISTS`
    ///    跑一遍，轻则往里塞进空表，重则报一句「no such column」把真正的原因（版本太新）
    ///    盖掉。
    /// 2. 切 WAL、建表（全部 `IF NOT EXISTS`，重复打开幂等）。
    /// 3. 文件里还没有版本记录（新建、空文件）→ 写入当前版本。
    ///
    /// 现在只有版本 1，「不一致」只可能是文件更新。以后改表结构：`SCHEMA_VERSION` +1，
    /// 并在第 1 步给旧版本补上迁移（跑完迁移再建表）。
    fn ensure_version(&mut self) -> rusqlite::Result<()> {
        if let Some(v) = self.stored_version()? {
            if v != SCHEMA_VERSION.to_string() {
                return Err(err(format!(
                    "extdict.db 的结构版本 {v} 比程序支持的 {SCHEMA_VERSION} 新，拒绝打开"
                )));
            }
        }
        // 与 Storage::open_raw 同一套 WAL 设置。后两项管磁盘占用：自动检查点放宽到
        // 2000 页，检查点之后把 -wal 截回 8MB——扩展词库导入不设上限，不截的话一次大
        // 导入之后 -wal 会一直停在几十上百 MB。
        self.conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA wal_autocheckpoint = 2000;
             PRAGMA journal_size_limit = 8388608;",
        )?;
        self.conn.execute_batch(SCHEMA)?;
        if self.stored_version()?.is_none() {
            // OR IGNORE：两个进程同时打开一个全新文件时，慢的一方会撞上快的一方刚写入
            // 的这一行，那不是错误。
            self.conn.execute(
                "INSERT OR IGNORE INTO ext_meta (key, value) VALUES ('schema_version', ?1)",
                params![SCHEMA_VERSION.to_string()],
            )?;
        }
        Ok(())
    }

    /// 读文件里记的结构版本。文件里没有 `ext_meta` 表（新建、空文件）或没有这一行 →
    /// `None`，由调用方按「第一次打开」处理。
    fn stored_version(&self) -> rusqlite::Result<Option<String>> {
        let has_meta: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ext_meta')",
            [],
            |r| r.get(0),
        )?;
        if !has_meta {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT value FROM ext_meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()
    }

    /// 测试辅助：取一个标量并转成字符串。
    #[cfg(test)]
    pub(crate) fn raw_query(&self, sql: &str) -> rusqlite::Result<String> {
        self.conn.query_row(sql, [], |r| r.get::<_, String>(0))
    }

    /// 测试辅助：执行一条写语句。写方法一律 `&mut self`（见模块头的读写约定），
    /// 所以调用处要先拿到 `let mut`。
    #[cfg(test)]
    pub(crate) fn raw_execute(&mut self, sql: &str) -> rusqlite::Result<usize> {
        self.conn.execute(sql, [])
    }

    // ── 分类 ──

    /// 全部分类，按 id 升序（= 创建顺序）。
    pub fn categories(&self) -> rusqlite::Result<Vec<ExtCategory>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {CATEGORY_COLUMNS} FROM ext_categories ORDER BY id"
        ))?;
        let rows = stmt.query_map([], Self::row_to_category)?;
        rows.collect()
    }

    /// 按 id 取一个分类；不存在 → `None`。
    pub fn category(&self, id: i64) -> rusqlite::Result<Option<ExtCategory>> {
        self.conn
            .query_row(
                &format!("SELECT {CATEGORY_COLUMNS} FROM ext_categories WHERE id = ?1"),
                params![id],
                Self::row_to_category,
            )
            .optional()
    }

    fn row_to_category(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExtCategory> {
        Ok(ExtCategory {
            id: row.get(0)?,
            name: row.get(1)?,
            enabled: row.get::<_, i64>(2)? != 0,
            version: row.get(3)?,
            auto_kind: row.get(4)?,
            source_name: row.get(5)?,
            word_count: row.get(6)?,
        })
    }

    /// 按种类找自动分类。
    pub fn find_auto(&self, auto_kind: &str) -> rusqlite::Result<Option<ExtCategory>> {
        self.conn
            .query_row(
                &format!("SELECT {CATEGORY_COLUMNS} FROM ext_categories WHERE auto_kind = ?1"),
                params![auto_kind],
                Self::row_to_category,
            )
            .optional()
    }

    /// 新建分类，返回 id。同一种类的自动分类已存在时返回它的 id，不新建。
    pub fn create_category(
        &mut self,
        name: &str,
        auto_kind: Option<&str>,
    ) -> rusqlite::Result<i64> {
        let name = name.trim();
        if name.is_empty() {
            return Err(err("分类名不能为空".to_string()));
        }
        let Some(kind) = auto_kind else {
            self.conn.execute(
                "INSERT INTO ext_categories (name, auto_kind, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?3)",
                params![name, auto_kind, now()],
            )?;
            return Ok(self.conn.last_insert_rowid());
        };
        // 自动分类：同一种类全库只能有一个，靠唯一索引兜底，不走「先查再插」——查和插
        // 之间，另一个进程可能正好建了同种分类。已存在时这次插入被忽略，读回已有的那个。
        // OR IGNORE 也会吞掉唯一索引以外的约束错误，所以读不回来必须报错，不能当成功。
        self.conn.execute(
            "INSERT OR IGNORE INTO ext_categories (name, auto_kind, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)",
            params![name, auto_kind, now()],
        )?;
        match self.find_auto(kind)? {
            Some(c) => Ok(c.id),
            None => Err(err(format!("自动分类（{kind}）没有被建出来"))),
        }
    }

    /// 改名。不改 version（不影响合并键）。分类不存在报错。
    pub fn rename_category(&mut self, id: i64, name: &str) -> rusqlite::Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(err("分类名不能为空".to_string()));
        }
        let n = self.conn.execute(
            "UPDATE ext_categories SET name = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, name, now()],
        )?;
        if n == 0 {
            return Err(err(format!("分类 {id} 不存在")));
        }
        Ok(())
    }

    /// 打开 / 关闭。不改 version：关闭着的分类不进合并键，键自然就变了。
    pub fn set_category_enabled(&mut self, id: i64, enabled: bool) -> rusqlite::Result<()> {
        let n = self.conn.execute(
            "UPDATE ext_categories SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, enabled as i64, now()],
        )?;
        if n == 0 {
            return Err(err(format!("分类 {id} 不存在")));
        }
        Ok(())
    }

    /// 删除分类，连带删它的全部词。分类不存在报错。
    pub fn delete_category(&mut self, id: i64) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        let n = tx.execute("DELETE FROM ext_categories WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(err(format!("分类 {id} 不存在")));
        }
        tx.execute("DELETE FROM ext_words WHERE category_id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    /// 清空分类里的全部词，分类保留。
    ///
    /// 总是把 version +1、`word_count` 归零——即使分类本来就是空的。空分类不进合并键，
    /// 所以多自增这一次不影响重算。分类不存在报错。
    pub fn clear_category(&mut self, id: i64) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM ext_words WHERE category_id = ?1", params![id])?;
        let bumped = tx.execute(
            "UPDATE ext_categories
             SET version = version + 1, word_count = 0, updated_at = ?2
             WHERE id = ?1",
            params![id, now()],
        )?;
        if bumped == 0 {
            return Err(err(format!("分类 {id} 不存在")));
        }
        tx.commit()?;
        Ok(())
    }

    /// 记下最近一次导入的文件名（仅展示）。分类不存在报错。
    pub fn set_category_source_name(&mut self, id: i64, name: &str) -> rusqlite::Result<()> {
        let n = self.conn.execute(
            "UPDATE ext_categories SET source_name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        if n == 0 {
            return Err(err(format!("分类 {id} 不存在")));
        }
        Ok(())
    }

    // ── 词条 ──

    /// 分类里的词条总数（现数 `ext_words`，不读分类上的冗余计数）。
    pub fn word_count(&self, category_id: i64) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM ext_words WHERE category_id = ?1",
            params![category_id],
            |r| r.get(0),
        )
    }

    /// 搜索串 → LIKE 模式（与系统词库页同一口径：两头加 `%`）。
    /// 空白串（含空串）→ `None`：等于不过滤，不值得为一个匹配一切的模式去全量扫描。
    fn like_pattern(filter: &str) -> Option<String> {
        if filter.trim().is_empty() {
            return None;
        }
        // 转义 LIKE 的通配符，用户输入的 % _ 不当通配符用
        let escaped = filter
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        Some(format!("%{escaped}%"))
    }

    /// 搜索命中的词条数（分页算总页数用）。`filter` 为空或全是空白时就是全部词条数。
    pub fn word_count_filtered(
        &self,
        category_id: i64,
        filter: Option<&str>,
    ) -> rusqlite::Result<i64> {
        let Some(pat) = filter.and_then(Self::like_pattern) else {
            return self.word_count(category_id);
        };
        let sql = format!("SELECT COUNT(*) FROM ext_words WHERE category_id = ?1 AND {FILTER_SQL}");
        // prepare_cached：管理器的翻页 / 搜索每敲一键都连发这一条
        self.conn
            .prepare_cached(&sql)?
            .query_row(params![category_id, pat], |r| r.get(0))
    }

    /// 一页词条，按 id 升序（= 导入顺序）。`filter` 为空或全是空白时不过滤；非空时与
    /// [`Self::word_count_filtered`] 用同一段判断条件筛，所以「算出来的总数」和「翻出来的
    /// 条数」永远对得上。
    pub fn words_page(
        &self,
        category_id: i64,
        filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> rusqlite::Result<Vec<ExtWord>> {
        let pat = filter.and_then(Self::like_pattern);
        let sql = format!(
            "SELECT id, simplified, pinyin, src_freq FROM ext_words
             WHERE category_id = ?1
               AND (?2 IS NULL OR {FILTER_SQL})
             ORDER BY id LIMIT ?3 OFFSET ?4"
        );
        // prepare_cached：翻页 / 搜索连发，编译好的语句复用
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(
            params![category_id, pat, limit as i64, offset as i64],
            |r| {
                Ok(ExtWord {
                    id: r.get(0)?,
                    simplified: r.get(1)?,
                    pinyin: r.get(2)?,
                    src_freq: r.get(3)?,
                })
            },
        )?;
        rows.collect()
    }

    /// 某分类的全部词，按 id 升序。构建合并基底用。
    pub fn all_words(
        &self,
        category_id: i64,
    ) -> rusqlite::Result<Vec<(String, String, Option<i64>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT simplified, pinyin, src_freq FROM ext_words WHERE category_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![category_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        rows.collect()
    }

    /// 批量写入。同分类内 `(词, 读音)` 已存在的行跳过（频率保留先导入的值）。
    /// 返回真正新增的条数；没有新增时不改 version。
    pub fn insert_words(
        &mut self,
        category_id: i64,
        words: &[(String, String, Option<i64>)],
    ) -> rusqlite::Result<usize> {
        if words.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO ext_words (category_id, simplified, pinyin, src_freq, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (text, pinyin, src_freq) in words {
                inserted += stmt.execute(params![category_id, text, pinyin, src_freq, now()])?;
            }
        }
        if inserted > 0 {
            // 分类不存在：下面的 UPDATE 更新不到行，整个事务回滚，不留孤儿词条
            let bumped = tx.execute(
                "UPDATE ext_categories
                 SET version = version + 1, word_count = word_count + ?2, updated_at = ?3
                 WHERE id = ?1",
                params![category_id, inserted as i64, now()],
            )?;
            if bumped == 0 {
                return Err(err(format!("分类 {category_id} 不存在")));
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// 批量删词，返回删掉的条数。内容变了，version 自增。
    pub fn delete_words(
        &mut self,
        category_id: i64,
        keys: &[(String, String)],
    ) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        let mut deleted = 0usize;
        {
            let mut stmt = tx.prepare(
                "DELETE FROM ext_words WHERE category_id = ?1 AND simplified = ?2 AND pinyin = ?3",
            )?;
            for (text, pinyin) in keys {
                deleted += stmt.execute(params![category_id, text, pinyin])?;
            }
        }
        if deleted > 0 {
            tx.execute(
                "UPDATE ext_categories
                 SET version = version + 1, word_count = word_count - ?2, updated_at = ?3
                 WHERE id = ?1",
                params![category_id, deleted as i64, now()],
            )?;
        }
        tx.commit()?;
        Ok(deleted)
    }

    /// 打开着的分类的 `(id, version)`，按 id 升序——合并键的输入。
    /// **排除空分类**：新建一个还没导入词的分类不改变合并键，也就不触发重算。
    pub fn enabled_signature(&self) -> rusqlite::Result<Vec<(i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, version FROM ext_categories WHERE enabled = 1 AND word_count > 0 ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }
}
