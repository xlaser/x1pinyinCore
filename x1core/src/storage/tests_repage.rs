//! 用户库页大小（落盘写放大优化）守护：新建用户库以 1024 建库、存量库
//! 只在部署期迁移、迁移逐表对账且可重入、合并布局的大库一律拒绝。
use super::repage::{auto_target, repage_user_db, AutoTarget, RepageError, TARGET_PAGE_SIZE};
use super::*;

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = crate::test_tmp::dir().join(format!(
        "x1pinyin_repage_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn page_size_of(path: &Path) -> i64 {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    conn.query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap()
}

/// 全部表的行数快照（与迁移工具同口径：动态枚举 sqlite_master，按表名排序）。
fn all_table_rows(path: &Path) -> Vec<(String, i64)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let names: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    names
        .into_iter()
        .map(|name| {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM \"{name}\""), [], |r| {
                    r.get(0)
                })
                .unwrap();
            (name, n)
        })
        .collect()
}

/// 造一个「旧默认页大小、WAL 模式、带数据」的独立用户库（= 存量用户的形态）。
fn build_legacy_user_db(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    conn.execute_batch(Storage::SCHEMA_USER).unwrap();
    for i in 0..40 {
        conn.execute(
            "INSERT INTO user_words(text, pinyin, user_freq, created_at, updated_at) VALUES(?1, ?2, 1, 0, 0)",
            params![format!("user_words-{i}"), format!("ci{i}")],
        )
        .unwrap();
    }
    for i in 0..7 {
        conn.execute(
            "INSERT INTO user_blacklist(text, updated_at) VALUES(?1, 0)",
            params![format!("user_blacklist-{i}")],
        )
        .unwrap();
    }
    for i in 0..5 {
        conn.execute(
            "INSERT INTO user_pins(input, slot, text, updated_at) VALUES(?1, 1, ?2, 0)",
            params![format!("user_pins-{i}"), format!("词{i}")],
        )
        .unwrap();
    }
    // 保持 WAL 模式关库（与线上用户库一致：引擎打开时恒设 WAL）。
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
}

#[test]
fn test_fresh_user_db_uses_1024_page_size_dict_untouched() {
    let dir = tmp_dir("fresh");
    let s = Storage::open_split(dir.join("dict.db"), dir.join("user.db")).unwrap();
    let user_ps: i64 = s
        .user()
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap();
    let dict_ps: i64 = s
        .dict
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_ps, TARGET_PAGE_SIZE, "新建用户库应以 1024 页建库");
    assert_eq!(
        dict_ps, 4096,
        "系统词库保持默认页大小（大库改小页只增读放大）"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_open_split_does_not_repage_existing_user_db() {
    // 启动不做维护。存量 4096 页的库打开后必须原样（迁移只在部署期）。
    let dir = tmp_dir("norepage");
    let user = dir.join("user.db");
    build_legacy_user_db(&user);
    assert_eq!(page_size_of(&user), 4096);
    let s = Storage::open_split(dir.join("dict.db"), &user).unwrap();
    let ps: i64 = s
        .user()
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ps, 4096, "打开存量库不得改页大小");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_repage_migrates_4096_to_1024_verifies_rows_and_is_idempotent() {
    let dir = tmp_dir("migrate");
    let user = dir.join("user.db");
    build_legacy_user_db(&user);
    let before = all_table_rows(&user);
    assert!(!before.is_empty());
    assert_eq!(page_size_of(&user), 4096, "前置：旧库是默认页大小");

    let report = repage_user_db(&user).unwrap();
    assert!(report.changed);
    assert_eq!(report.from_page_size, 4096);
    assert_eq!(report.to_page_size, TARGET_PAGE_SIZE);
    // 逐表行数与迁移前一致（端到端对账，不只看完整性）。
    let mut after = report.tables.clone();
    after.sort();
    assert_eq!(after, before, "迁移前后逐表行数必须一致");
    // 备份留下且是迁移前的形态。
    let backup = report.backup.expect("changed=true 必须有备份");
    assert!(backup.exists(), "备份文件必须存在");
    assert_eq!(page_size_of(&backup), 4096, "备份应是迁移前的 4096 页库");
    assert_eq!(page_size_of(&user), TARGET_PAGE_SIZE);

    // 库本身健康、落在 rollback 模式（干净单文件，WAL 由引擎打开时恢复）、边车已清。
    let conn = Connection::open(&user).unwrap();
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        mode.to_lowercase(),
        "delete",
        "迁移工具停在 rollback 模式，不切 WAL"
    );
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM user_words", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 40);
    drop(conn);
    assert!(!dir.join("user.db-wal").exists(), "迁移后不得残留预写日志");
    assert!(!dir.join("user.db-shm").exists(), "迁移后不得残留共享索引");

    // 可重入：已经是目标页大小 → 不再动库、不产生新备份。
    let again = repage_user_db(&user).unwrap();
    assert!(!again.changed);
    assert!(again.backup.is_none());
    assert_eq!(again.to_page_size, TARGET_PAGE_SIZE);

    // 迁移后的库引擎能正常打开并读写：打开即恢复 WAL、页大小保持 1024、仍不触发再迁移。
    let mut s = Storage::open_split(dir.join("dict.db"), &user).unwrap();
    let mode: String = s
        .user()
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal", "引擎打开时恢复 WAL 模式");
    let ps: i64 = s
        .user()
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ps, TARGET_PAGE_SIZE, "打开不得改页大小");
    s.upsert_user_words_batch(&[("新词".to_string(), "xin ci".to_string(), 3)])
        .unwrap();
    let got: i64 = s
        .user()
        .query_row(
            "SELECT user_freq FROM user_words WHERE text='新词'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(got, 3);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_repage_refuses_merged_layout_and_missing_file() {
    let dir = tmp_dir("refuse");
    // 合并布局（含 x1dict_words）：拒绝且库原样。
    let merged = dir.join("merged.db");
    {
        let s = Storage::open(&merged).unwrap();
        let ps: i64 = s
            .dict
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ps, 4096);
    }
    let size_before = std::fs::metadata(&merged).unwrap().len();
    match repage_user_db(&merged) {
        Err(RepageError::Refused(_)) => {}
        other => panic!("合并布局应被拒绝，实际 {other:?}"),
    }
    assert_eq!(page_size_of(&merged), 4096);
    assert_eq!(
        std::fs::metadata(&merged).unwrap().len(),
        size_before,
        "拒绝时不得改动库"
    );
    // 不存在的文件：拒绝，且不得把文件建出来。
    let missing = dir.join("nope.db");
    match repage_user_db(&missing) {
        Err(RepageError::Refused(_)) => {}
        other => panic!("不存在的库应被拒绝，实际 {other:?}"),
    }
    assert!(!missing.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_auto_target_picks_user_db_and_skips_other_layouts() {
    // 部署链入口 `user_db_repage --auto` 的布局判定：只认双库布局的 user.db；
    // 合并/单库布局与空目录都跳过，绝不猜别的库。
    let dir = tmp_dir("autotarget");
    assert_eq!(
        auto_target(&dir),
        AutoTarget::Missing,
        "空目录 = 无迁移对象"
    );

    let merged = dir.join("x1pinyin.db");
    std::fs::write(&merged, b"x").unwrap();
    assert_eq!(
        auto_target(&dir),
        AutoTarget::MergedLayout,
        "有 x1pinyin.db 无 user.db = 合并/单库布局，跳过"
    );

    let user = dir.join("user.db");
    std::fs::write(&user, b"x").unwrap();
    assert_eq!(
        auto_target(&dir),
        AutoTarget::UserDb(user.clone()),
        "双库布局取 user.db 为迁移对象"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
