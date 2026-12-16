//! 用户库页大小迁移（落盘写放大优化）：4096 → 1024。
//!
//! **为什么**：学习数据每次落盘要触碰约 15 个页（10 张表 / 索引各一页），WAL 模式下
//! 每个被改的页都整页写进预写日志、检查点再整页写回主库——写入量与**页大小**成正比。
//! 同一份活库副本实测（40 次「提交 + 落盘」）：页 4096 = 63KB/次、2048 = 48KB、
//! 1024 = 31KB。合并事务没有收益（各页互不相同），页大小才是单次写入量的决定因素。
//!
//! **何时调用**：只在**部署期**、输入法已停止时跑（部署脚本调 `user_db_repage`
//! 工具；Windows 部署链调同一个 exe）。不在 `Storage::open` 里做——启动路径不做维护。
//! 新建的用户库直接以 1024 建库（`Storage::open_raw`，必须在 `journal_mode=WAL`
//! **之前**设：WAL 切换本身就会写入第一页，页大小随之定死）。
//!
//! **只迁移独立用户库**：库里有 `x1dict_words`（合并布局 / 系统词库）一律拒绝——
//! 32MB 的词库改小页只会增加读放大，没有收益。

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 目标页大小（字节）。
pub const TARGET_PAGE_SIZE: i64 = 1024;

/// 数据目录里「该不该有迁移对象」的布局判定（`user_db_repage --auto` 用）。
///
/// 双库布局 = `user.db`（迁移对象）；合并/单库布局 = `x1pinyin.db`
/// （含 `x1dict_words`，`repage_user_db` 会拒绝，部署链直接跳过）；两者都不在 =
/// 还没打过字（新建库由引擎直接以 1024 建，无需迁移）。
///
/// 只做文件名判断、不打开库：判断错最多让迁移失败（`repage_user_db` 自己还有
/// `x1dict_words` 护栏），不会改错库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoTarget {
    /// 独立用户库的路径（迁移对象）。
    UserDb(PathBuf),
    /// 合并/单库布局（`x1pinyin.db` 存在、没有独立 user.db）——跳过。
    MergedLayout,
    /// 数据目录里没有可迁移的用户库（尚未使用 / 目录为空）——跳过。
    Missing,
}

/// 在给定数据目录里判定迁移对象（纯函数，可单测）。
pub fn auto_target(dir: &Path) -> AutoTarget {
    let user = dir.join("user.db");
    if user.is_file() {
        return AutoTarget::UserDb(user);
    }
    if dir.join("x1pinyin.db").is_file() {
        return AutoTarget::MergedLayout;
    }
    AutoTarget::Missing
}

/// 迁移结果（供工具打印与测试断言）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepageReport {
    /// 迁移前的页大小；无需迁移时等于目标值。
    pub from_page_size: i64,
    /// 迁移后的页大小。
    pub to_page_size: i64,
    /// 是否真的重建了库文件。
    pub changed: bool,
    /// 迁移前的一致性备份路径（`changed == false` 时为 None）。
    pub backup: Option<PathBuf>,
    /// 迁移前后逐表行数（表名, 行数），两端一致才算成功。
    pub tables: Vec<(String, i64)>,
}

/// 迁移失败原因。
#[derive(Debug)]
pub enum RepageError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// 前置条件不满足，库未做任何改动。
    Refused(String),
    /// 迁移后校验不过；库已从备份恢复原样。
    Verify(String),
}

impl std::fmt::Display for RepageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RepageError::Sqlite(e) => write!(f, "数据库错误: {e}"),
            RepageError::Io(e) => write!(f, "文件错误: {e}"),
            RepageError::Refused(m) => write!(f, "不满足迁移条件: {m}"),
            RepageError::Verify(m) => write!(f, "迁移后校验失败（已恢复原库）: {m}"),
        }
    }
}

impl From<rusqlite::Error> for RepageError {
    fn from(e: rusqlite::Error) -> Self {
        RepageError::Sqlite(e)
    }
}
impl From<std::io::Error> for RepageError {
    fn from(e: std::io::Error) -> Self {
        RepageError::Io(e)
    }
}

fn integrity_ok(conn: &Connection) -> Result<bool, RepageError> {
    let v: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    Ok(v == "ok")
}

/// 全部用户表的行数快照（按表名排序；动态枚举，不依赖表清单常量）。
fn table_rows(conn: &Connection) -> Result<Vec<(String, i64)>, RepageError> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        // 表名来自 sqlite_master（本库自建，无外部输入）；逐表 COUNT(*) 做端到端对账。
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{name}\""), [], |r| {
            r.get(0)
        })?;
        out.push((name, n));
    }
    Ok(out)
}

fn page_size(conn: &Connection) -> Result<i64, RepageError> {
    Ok(conn.query_row("PRAGMA page_size", [], |r| r.get(0))?)
}

/// 把独立用户库的页大小迁移到 [`TARGET_PAGE_SIZE`]（幂等）。
///
/// 流程：护栏检查 → 折叠预写日志 → 完整性检查 → 逐表行数快照 → 一致性备份 →
/// 切回 rollback 模式 → 设页大小 → `VACUUM` 重建 → 校验（页大小 / 完整性 /
/// 逐表行数）。切换之后的任何一步失败都从备份恢复原库再报错。迁移后的库停在
/// rollback 模式（干净的单文件），由引擎打开时恢复 WAL。
///
/// 调用方保证：输入法已停止（库无并发写入者）。
pub fn repage_user_db(path: &Path) -> Result<RepageReport, RepageError> {
    if !path.exists() {
        return Err(RepageError::Refused(format!(
            "库文件不存在: {}",
            path.display()
        )));
    }
    // 不经 Storage::open_raw：那里会先切 WAL 并做 schema 初始化，而迁移要在
    // 「沿用库自身模式、不动 schema」的裸连接上做。
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_millis(3000))?;
    // 关闭语句缓存：`VACUUM` 要求本连接没有任何仍持有游标的语句（否则报
    // SQLITE_LOCKED "database table is locked"）——rusqlite 默认把用过的 prepared
    // statement 留在缓存里，迁移连接只跑一次，不需要缓存。
    conn.set_prepared_statement_cache_capacity(0);

    let merged: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='x1dict_words')",
        [],
        |r| r.get(0),
    )?;
    if merged {
        return Err(RepageError::Refused(
            "库里有 x1dict_words（合并布局 / 系统词库），只迁移独立用户库".into(),
        ));
    }
    let from = page_size(&conn)?;
    if from == TARGET_PAGE_SIZE {
        return Ok(RepageReport {
            from_page_size: from,
            to_page_size: from,
            changed: false,
            backup: None,
            tables: Vec::new(),
        });
    }

    // 把预写日志折叠进主文件：之后的完整性检查、行数快照、文件备份看到的是全部已提交数据。
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    if !integrity_ok(&conn)? {
        return Err(RepageError::Refused(
            "完整性检查未通过（先修复再迁移）".into(),
        ));
    }
    let before = table_rows(&conn)?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // 备份名沿用部署脚本的 `<库>.bak.<标记>` 约定——部署脚本按该前缀收敛到最近 3 份。
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "user.db".to_string());
    let backup = path.with_file_name(format!("{file_name}.bak.repage-{stamp}"));
    std::fs::copy(path, &backup)?;

    // 迁移主体：返回校验通过后的页大小；任何 Err 都由下方统一恢复备份。
    let run = || -> Result<(i64, Vec<(String, i64)>), RepageError> {
        // WAL 模式下不能直接改页大小，必须先切回 rollback 模式（实测）。
        let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(RepageError::Verify(format!(
                "切回 rollback 模式失败（{mode}）"
            )));
        }
        conn.execute_batch(&format!("PRAGMA page_size = {TARGET_PAGE_SIZE};"))?;
        conn.execute_batch("VACUUM;")?;
        let to = page_size(&conn)?;
        if !integrity_ok(&conn)? {
            return Err(RepageError::Verify("迁移后完整性检查未通过".into()));
        }
        let after = table_rows(&conn)?;
        if before != after {
            return Err(RepageError::Verify(format!(
                "迁移前后行数不一致：前 {before:?} / 后 {after:?}"
            )));
        }
        if to != TARGET_PAGE_SIZE {
            return Err(RepageError::Verify(format!(
                "VACUUM 后页大小仍为 {to}（目标 {TARGET_PAGE_SIZE}）"
            )));
        }
        Ok((to, after))
    };
    let outcome = run();
    let (to, tables) = match outcome {
        Ok(v) => v,
        Err(e) => {
            // 恢复原库：覆盖主文件并清掉迁移留下的边车（调用方保证此刻无并发写入）。
            drop(conn);
            let _ = std::fs::copy(&backup, path);
            for ext in ["wal", "shm"] {
                let _ = std::fs::remove_file(PathBuf::from(format!("{}-{ext}", path.display())));
            }
            return Err(e);
        }
    };

    // 迁移后的库停在 rollback（DELETE）模式——**不在这里切回 WAL**：实测同一连接
    // 在 VACUUM + 校验查询之后再执行 `PRAGMA journal_mode=WAL` 会报
    // SQLITE_LOCKED "database table is locked"（原因未定位，换新连接才行）。
    // 不需要绕：引擎 `Storage::open_raw` 每次打开都设 WAL，下一个打开者自然恢复。
    // 此刻库里没有预写日志，是干净的单文件，正好留给部署流程。
    drop(conn);
    // 清掉迁移前的边车（旧 WAL 已折叠进主文件；输入法启动时按需重建）。
    for ext in ["wal", "shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!("{}-{ext}", path.display())));
    }

    Ok(RepageReport {
        from_page_size: from,
        to_page_size: to,
        changed: true,
        backup: Some(backup),
        tables,
    })
}
