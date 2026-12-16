//! 个人学习成果层的引擎侧支撑。
//!
//! 三件事：
//! 1. **建表**：种子侧七张 `learn_*` 学习专表（工具投放时
//!    整表重建，引擎只读）；用户侧 `user_x1dict_edits`（系统词手动修正的待上交记录）
//!    与 `learning_spreaded`（铺回水位）。黑名单不在其中：黑名单
//!    只当清理指令，投种子时删整词与词元关联，种子与用户机器上都不带名单）。
//! 2. **记修正**：系统词的四个写入口各补一句，把人工修正记进 `user_x1dict_edits`。
//! 3. **铺回**：`spread_learning_layer` 把种子学习专表按主键补进本机学习库，已有的
//!    键不动。
//!
//! 本模块只做「建表 + 一次性的文件级搬运 + 一行记录」，不含任何查询/排序语义。

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::Path;

/// 种子侧：七张学习专表。结构镜像本机表，去掉自增 id。
///
/// 不并入 `x1dict_content_hash`：学习数据更新不该让所有机器重铺 32MB 系统库，
/// 它有独立的版本号 `learning_layer_hash`（工具投完写入，引擎只比较不计算）。
pub(crate) const SCHEMA_LEARNING_LAYER: &str = r#"
CREATE TABLE IF NOT EXISTS learn_user_counts (
    text       TEXT PRIMARY KEY,
    count      INTEGER NOT NULL,
    updated_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS learn_user_pinyin_counts (
    text       TEXT NOT NULL,
    pinyin     TEXT NOT NULL,
    count      INTEGER NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY (text, pinyin)
);
CREATE TABLE IF NOT EXISTS learn_user_english_counts (
    word       TEXT PRIMARY KEY,
    count      INTEGER NOT NULL,
    updated_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS learn_user_bigram_counts (
    prev       TEXT NOT NULL,
    text       TEXT NOT NULL,
    count      INTEGER NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY (prev, text)
);
CREATE TABLE IF NOT EXISTS learn_user_trigram_counts (
    prev2      TEXT NOT NULL,
    prev1      TEXT NOT NULL,
    text       TEXT NOT NULL,
    count      INTEGER NOT NULL,
    updated_at REAL NOT NULL,
    PRIMARY KEY (prev2, prev1, text)
);
CREATE TABLE IF NOT EXISTS learn_competition (
    layer    INTEGER NOT NULL,
    ctx      TEXT NOT NULL,
    word     TEXT NOT NULL,
    selects  INTEGER NOT NULL,
    PRIMARY KEY (layer, ctx, word)
);
CREATE TABLE IF NOT EXISTS learn_competition_totals (
    layer    INTEGER NOT NULL,
    ctx      TEXT NOT NULL,
    total    INTEGER NOT NULL,
    PRIMARY KEY (layer, ctx)
);
"#;

/// 用户侧：系统词手动修正的待上交记录 + 铺回水位。
///
/// `user_x1dict_edits.op`：1 = 该读音存在（新增 / 改读音 / 改词频），0 = 已删除。
/// `learning_spreaded.key`：主键各列用 `\u{1}` 连接。
pub(crate) const SCHEMA_USER_LEARNING: &str = r#"
CREATE TABLE IF NOT EXISTS user_x1dict_edits (
    simplified TEXT NOT NULL,
    pinyin     TEXT NOT NULL,
    op         INTEGER NOT NULL,
    freq       INTEGER,
    is_primary INTEGER,
    updated_at REAL NOT NULL,
    PRIMARY KEY (simplified, pinyin)
);
CREATE TABLE IF NOT EXISTS learning_spreaded (
    table_name TEXT NOT NULL,
    key         TEXT NOT NULL,
    value       INTEGER NOT NULL,
    PRIMARY KEY (table_name, key)
);
"#;

impl super::Storage {
    /// 在系统库连接上建七张学习专表（`CREATE TABLE IF NOT EXISTS`，幂等；表已存在时
    /// 不产生写入）。挂在 `run_dict_migrations` 末尾：分离与合并两条打开路径都会走到。
    pub(crate) fn ensure_learning_layer_tables(&self) -> rusqlite::Result<()> {
        self.conn().execute_batch(SCHEMA_LEARNING_LAYER)
    }

    /// 记一条系统词修正：该读音存在（新增 / 改读音 / 改词频）。
    ///
    /// 写失败静默（与 `mark_local_correction` 同款）：修正是可选的累积功能，不能让
    /// 「改系统词」这件主流程因为记不上账而失败。
    pub(crate) fn record_x1dict_edit(
        &mut self,
        simplified: &str,
        pinyin: &str,
        freq: i64,
        is_primary: bool,
    ) {
        let _ = self.user_mut().execute(
            "INSERT OR REPLACE INTO user_x1dict_edits
                (simplified, pinyin, op, freq, is_primary, updated_at)
             VALUES (?1, ?2, 1, ?3, ?4, ?5)",
            rusqlite::params![simplified, pinyin, freq, is_primary as i64, now_unix_real()],
        );
    }

    /// 记一条系统词修正：该读音已删除。删不存在的读音也记——表达「这个读音不该
    /// 出现」，种子换代把它带回来时，投的动作会按这条再删一次。
    pub(crate) fn record_x1dict_deleted(&mut self, simplified: &str, pinyin: &str) {
        let _ = self.user_mut().execute(
            "INSERT OR REPLACE INTO user_x1dict_edits
                (simplified, pinyin, op, freq, is_primary, updated_at)
             VALUES (?1, ?2, 0, NULL, NULL, ?3)",
            rusqlite::params![simplified, pinyin, now_unix_real()],
        );
    }

    /// 某个词当前在系统词表里的全部读音（整词删除前取一份，好逐个记修正）。
    pub(crate) fn x1dict_readings(&self, simplified: &str) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self
            .conn()
            .prepare("SELECT pinyin FROM x1dict_words WHERE simplified = ?1")?;
        let rows = stmt.query_map(rusqlite::params![simplified], |r| r.get(0))?;
        rows.collect()
    }
}

/// 种子 db_meta：学习层内容哈希。工具投完写入；引擎只比较字符串，不自己算。
pub const SEED_LEARNING_HASH_KEY: &str = "learning_layer_hash";
/// 本机 db_meta：上次铺回时的种子学习层哈希。
const SPREAD_HASH_KEY: &str = "learning_spread_hash";
/// 本机 db_meta：铺回后各目标表行数，形如 `user_counts=34;user_bigram_counts=…`。
const SPREAD_ROWS_KEY: &str = "learning_spread_rows";

/// 一张学习专表怎么铺回本机。
pub(crate) struct SpreadTable {
    /// 种子里的专表名
    learn: &'static str,
    /// 本机目标表名
    pub(crate) target: &'static str,
    /// 键列（目标表的主键列，顺序与建表语句一致）
    keys: &'static [&'static str],
    /// 随行携带的其余列（时间戳），排在键列之后
    extras: &'static [&'static str],
    /// 计数列；空串 = 该表没有计数列（水位值记 1）。现在七张表都有计数列，空串分支
    /// 留着以备将来再来一张非计数表（黑名单曾走这条分支）
    value: &'static str,
}

/// 七张专表的铺回顺序。`learning_spread_rows` 按这个顺序记录。
/// 黑名单不在其中：黑名单只当清理指令，不随包、不铺回——
/// 引擎的运行时名单只含本会话内用户亲手删除的文本，启动时不再从本机库装载。
pub(crate) const SPREAD_TABLES: &[SpreadTable] = &[
    SpreadTable {
        learn: "learn_user_counts",
        target: "user_counts",
        keys: &["text"],
        extras: &["updated_at"],
        value: "count",
    },
    SpreadTable {
        learn: "learn_user_pinyin_counts",
        target: "user_pinyin_counts",
        keys: &["text", "pinyin"],
        extras: &["updated_at"],
        value: "count",
    },
    SpreadTable {
        learn: "learn_user_english_counts",
        target: "user_english_counts",
        keys: &["word"],
        extras: &["updated_at"],
        value: "count",
    },
    SpreadTable {
        learn: "learn_user_bigram_counts",
        target: "user_bigram_counts",
        keys: &["prev", "text"],
        extras: &["updated_at"],
        value: "count",
    },
    SpreadTable {
        learn: "learn_user_trigram_counts",
        target: "user_trigram_counts",
        keys: &["prev2", "prev1", "text"],
        extras: &["updated_at"],
        value: "count",
    },
    SpreadTable {
        learn: "learn_competition",
        target: "competition",
        keys: &["layer", "ctx", "word"],
        extras: &[],
        value: "selects",
    },
    SpreadTable {
        learn: "learn_competition_totals",
        target: "competition_totals",
        keys: &["layer", "ctx"],
        extras: &[],
        value: "total",
    },
];

/// 铺回结果（供两端引导链打日志）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadReport {
    /// true = 没有执行铺回（门控通过、被关闭，或种子没有学习层）
    pub skipped: bool,
    /// 跳过原因；`skipped` 为 true 时有值
    pub reason: Option<&'static str>,
    /// 逐表补入行数 (目标表名, 行数)
    pub inserted: Vec<(&'static str, usize)>,
    /// 本次是否新建了 user.db
    pub created_user_db: bool,
}

impl SpreadReport {
    fn skipped(reason: &'static str) -> Self {
        Self {
            skipped: true,
            reason: Some(reason),
            inserted: Vec::new(),
            created_user_db: false,
        }
    }
}

/// 把种子里的学习专表按主键补进本机学习库（只补缺失，已有的键不动）。
///
/// 调用时机：两条引导链都在**引擎创建之前**调用。引擎启动时一次性把学习表读进
/// 内存，之后的落盘以内存为准，会删掉它不知道的行——铺晚了等于没铺。
///
/// 失败由调用方记日志，不阻塞引导：本机照常运行，下次启动重试。
/// 逃生口 `X1_LEARNING_SPREAD=0` 完全跳过，用于排查组词问题。
pub fn spread_learning_layer(seed_db: &Path, user_db: &Path) -> rusqlite::Result<SpreadReport> {
    let enabled = std::env::var("X1_LEARNING_SPREAD")
        .map(|v| v != "0")
        .unwrap_or(true);
    spread_learning_layer_with(seed_db, user_db, enabled)
}

/// 开关由调用方给：环境变量在测试里没法并发改。
fn spread_learning_layer_with(
    seed_db: &Path,
    user_db: &Path,
    enabled: bool,
) -> rusqlite::Result<SpreadReport> {
    if !enabled {
        return Ok(SpreadReport::skipped("X1_LEARNING_SPREAD=0"));
    }
    // 种子没有学习层（工具还没投过，或种子不可读）→ 什么都不做，也不碰 user.db
    let Some(seed_hash) = read_seed_learning_hash(seed_db)? else {
        return Ok(SpreadReport::skipped("种子没有学习层"));
    };
    let (user, created) = open_user_db(user_db)?;
    spread_into(user, created, seed_db, &seed_hash)
}

/// 测试专用：开关由调用方给。
#[cfg(test)]
pub(crate) fn spread_for_test(
    seed_db: &Path,
    user_db: &Path,
    enabled: bool,
) -> rusqlite::Result<SpreadReport> {
    spread_learning_layer_with(seed_db, user_db, enabled)
}

/// 门控通过就跳过；否则整批铺回并记录版本。
fn spread_into(
    user: super::Storage,
    created: bool,
    seed_db: &Path,
    seed_hash: &str,
) -> rusqlite::Result<SpreadReport> {
    if !created && spread_up_to_date(user.user(), seed_hash)? {
        return Ok(SpreadReport::skipped("学习层版本一致"));
    }
    let inserted = spread_all(seed_db, user, seed_hash)?;
    Ok(SpreadReport {
        skipped: false,
        reason: None,
        inserted,
        created_user_db: created,
    })
}

/// 只读打开种子，读学习层版本号。没有该键、或种子没有 db_meta 表 → None（当作没有
/// 学习层）；种子打不开才是错误，交给调用方记日志。
fn read_seed_learning_hash(seed_db: &Path) -> rusqlite::Result<Option<String>> {
    let conn = open_seed_readonly(seed_db)?;
    let hash: Result<String, rusqlite::Error> = conn.query_row(
        "SELECT value FROM db_meta WHERE key = ?1",
        params![SEED_LEARNING_HASH_KEY],
        |r| r.get(0),
    );
    Ok(match hash {
        Ok(v) => Some(v),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        // 「no such table: db_meta」= 这个文件不是带元数据的种子；其它错误照常上报
        Err(e) if e.to_string().contains("no such table") => None,
        Err(e) => return Err(e),
    })
}

/// 种子一律只读打开：安装目录与签名 bundle 旁边绝不能产生文件。
fn open_seed_readonly(seed_db: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        seed_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_millis(3000))?;
    Ok(conn)
}

/// 本机 db_meta 单键（读不到都算没有）。
fn read_meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let v: Option<String> = conn
        .query_row(
            "SELECT value FROM db_meta WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v)
}

/// 门控：上次铺回的哈希等于种子学习层版本，且每张目标表当前行数不小于铺回后记下的
/// 行数。行数能发现「被清空」「被词库工具重置」「被结构预检隔离后重建」——这三种
/// 情况都必须重铺，所以触发不能做成一次性标记。
fn spread_up_to_date(conn: &Connection, seed_hash: &str) -> rusqlite::Result<bool> {
    let Some(last_hash) = read_meta(conn, SPREAD_HASH_KEY)? else {
        return Ok(false);
    };
    if last_hash != seed_hash {
        return Ok(false);
    }
    let Some(recorded) = read_meta(conn, SPREAD_ROWS_KEY)? else {
        return Ok(false);
    };
    let recorded = parse_rows(&recorded);
    for t in SPREAD_TABLES {
        if table_count(conn, t.target)? < recorded.get(t.target).copied().unwrap_or(0) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `a=1;b=2;` → {a: 1, b: 2}。
fn parse_rows(s: &str) -> std::collections::HashMap<&str, i64> {
    s.split(';')
        .filter(|part| !part.is_empty())
        .map(|part| part.split_once('=').unwrap_or(("", "0")))
        .map(|(k, v)| (k, v.parse().unwrap_or(0)))
        .collect()
}

/// 打开 user.db；文件不存在时按用户角色新建。返回 (持有该连接的 Storage, 是否新建)。
/// 库函数不建目录（与迁移函数一致，由调用方保证）。
///
/// 新建时页大小 1024 必须先于任何写入（第一页一落盘页大小就定死了，同
/// `migrate_split_user_db_if_needed`），并写 `split_migrated` 标记——否则用户词表
/// 为空、目录里又还留着旧单库时，下次启动会重新触发迁移。
///
/// 已存在的库**不**补这个标记：曾回退过合并模式的机器靠「无标记 + 用户词表为空」
/// 触发迁移，把那段时间的学习数据带进来，这条路径不能动。
fn open_user_db(user_db: &Path) -> rusqlite::Result<(super::Storage, bool)> {
    if user_db.exists() {
        let conn = Connection::open(user_db)?;
        conn.busy_timeout(std::time::Duration::from_millis(3000))?;
        return Ok((storage_on(conn), false));
    }
    let conn = Connection::open(user_db)?;
    conn.busy_timeout(std::time::Duration::from_millis(3000))?;
    {
        let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        if pages == 0 {
            conn.execute_batch(&format!(
                "PRAGMA page_size = {};",
                crate::storage::repage::TARGET_PAGE_SIZE
            ))?;
        }
    }
    let mut user = storage_on(conn);
    user.init_user_schema_only()?;
    user.user_mut().execute(
        "INSERT OR REPLACE INTO db_meta(key, value) VALUES('split_migrated', ?1)",
        params![now_unix_real().to_string()],
    )?;
    Ok((user, true))
}

/// 把一条连接包装成「用户角色」的 Storage：`user` 置 None，`user_mut()` 回落到这条
/// 连接（与迁移函数同款写法）。
fn storage_on(conn: Connection) -> super::Storage {
    super::Storage {
        dict: conn,
        user: None,
        dict_path: None,
    }
}

/// 整批一个事务：逐表把种子专表的行按主键 `INSERT OR IGNORE` 进本机，实际补入的键
/// 记进 `learning_spreaded`（铺回水位），最后记下版本与各表行数。中途失败整体回滚。
///
/// 种子以**只读**挂在同一条连接上，倒手全部在 SQLite 内部完成（见 [`spread_one`]）。
/// 挂载先于开事务（事务里不能 ATTACH）；连接随 Storage 释放时自动卸载。
fn spread_all(
    seed_db: &Path,
    mut user: super::Storage,
    seed_hash: &str,
) -> rusqlite::Result<Vec<(&'static str, usize)>> {
    // 老库可能缺表；建表幂等，表已存在时不产生写入
    user.init_user_schema_only()?;
    let conn = user.user_mut();
    conn.execute("ATTACH DATABASE ?1 AS seed", params![readonly_uri(seed_db)])?;
    let tx = conn.transaction()?;
    let mut inserted = Vec::with_capacity(SPREAD_TABLES.len());
    let mut rows = String::new();
    for t in SPREAD_TABLES {
        let n = spread_one(&tx, t)?;
        inserted.push((t.target, n));
        // 行数取铺回后的现数，含本机原有的行
        rows.push_str(&format!("{}={};", t.target, table_count(&tx, t.target)?));
    }
    // 记录与铺回同一事务
    tx.execute(
        "INSERT OR REPLACE INTO db_meta(key, value) VALUES (?1, ?2)",
        params![SPREAD_HASH_KEY, seed_hash],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO db_meta(key, value) VALUES (?1, ?2)",
        params![SPREAD_ROWS_KEY, rows],
    )?;
    tx.commit()?;
    Ok(inserted)
}

fn table_count(conn: &Connection, table: &str) -> rusqlite::Result<i64> {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
}

/// 一张表，两条跨库语句：① 给「目标表里还没有的键」记水位——这些正是下一步要补入
/// 的行；② 按主键 `INSERT OR IGNORE` 补缺失。返回补入行数（② 的修改行数）。
///
/// 行数据不经 Rust 倒手——逐行读出再绑定回去实测 68500 行要 136ms，超出 100ms
/// 预算。不能合并成一条语句：SQLite 不允许 `WITH` 子句里放 `INSERT`。
///
/// 列顺序固定为「键列、随行列、计数列」；没有计数列的表（现在没有）不读也不写，水位值记 1。
/// 水位键是主键各列用 `\u{1}` 连接的文本：`char(1)` 即该字符，`||` 把整数键转成
/// 十进制文本（与工具侧读水位表的约定一致）。
fn spread_one(tx: &rusqlite::Transaction<'_>, t: &SpreadTable) -> rusqlite::Result<usize> {
    let has_value = !t.value.is_empty();
    let mut cols: Vec<&str> = t.keys.to_vec();
    cols.extend_from_slice(t.extras);
    if has_value {
        cols.push(t.value);
    }
    let cols = cols
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let seed = format!("\"seed\".\"{}\"", t.learn);
    let target = t.target;
    // 键相等条件走目标表主键；水位键与水位值取自种子行
    let key_match = t
        .keys
        .iter()
        .map(|c| format!("t.\"{c}\" = s.\"{c}\""))
        .collect::<Vec<_>>()
        .join(" AND ");
    let key_expr = t
        .keys
        .iter()
        .map(|c| format!("s.\"{c}\""))
        .collect::<Vec<_>>()
        .join(" || char(1) || ");
    let value_expr = if has_value {
        format!("s.\"{}\"", t.value)
    } else {
        "1".to_string()
    };

    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO learning_spreaded (table_name, key, value)
             SELECT '{target}', {key_expr}, {value_expr}
             FROM {seed} AS s
             WHERE NOT EXISTS (SELECT 1 FROM \"{target}\" AS t WHERE {key_match})"
        ),
        [],
    )?;
    let inserted = tx.execute(
        &format!(
            "INSERT OR IGNORE INTO \"{target}\" ({cols})
             SELECT {cols} FROM {seed}"
        ),
        [],
    )?;
    Ok(inserted)
}

/// 把种子路径编成只读 URI：`file:/绝对路径?mode=ro`。ATTACH 默认跟随主连接的读写
/// 模式，只有 URI 能单独声明只读——种子必须只读。`/` 与 unreserved 字符
/// 原样保留，其余字节（空格、中文、`?` `#` `%`）做百分号编码；Windows 的反斜杠换成
/// `/`，盘符路径写成 `file:///C:/…`。
fn readonly_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut uri = if text.as_bytes().get(1) == Some(&b':') {
        String::from("file:///")
    } else {
        String::from("file:")
    };
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(b as char)
            }
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri.push_str("?mode=ro");
    uri
}

/// 当前 Unix 秒（带小数）。`user_x1dict_edits.updated_at` 是 REAL，与库内其它时间戳同款。
fn now_unix_real() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
