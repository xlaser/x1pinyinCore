//! 个人学习成果层的引擎侧守护测试。
//!
//! 一切产物落 `crate::test_tmp::dir()`，种子只用现造的小库或仓库种子的副本。

use crate::storage::learning_layer::{spread_learning_layer, SPREAD_TABLES};
use crate::storage::{Storage, X1DictWord};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    let d = crate::test_tmp::dir().join(format!("x1_learning_{tag}_{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn table_exists(db: &Path, table: &str) -> bool {
    let conn = Connection::open(db).unwrap();
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        rusqlite::params![table],
        |r| r.get(0),
    )
    .unwrap()
}

fn count(db: &Path, table: &str) -> i64 {
    let conn = Connection::open(db).unwrap();
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// 造一份小种子：合并模式打开会把全部表建齐（含七张 `learn_*`），`fill` 写入学习层，
/// 然后切回 DELETE journal。交付种子恒 DELETE 形态——只读连接打开 WAL
/// 形态的库要在旁边建 -shm，测试用的种子必须同形态。
fn make_seed(dir: &Path, hash: Option<&str>, fill: impl FnOnce(&Connection)) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let seed = dir.join("seed.db");
    {
        let s = Storage::open(&seed).unwrap();
        fill(s.conn());
        if let Some(h) = hash {
            s.conn()
                .execute(
                    "INSERT OR REPLACE INTO db_meta(key, value) VALUES('learning_layer_hash', ?1)",
                    rusqlite::params![h],
                )
                .unwrap();
        }
    }
    Connection::open(&seed)
        .unwrap()
        .execute_batch("PRAGMA journal_mode = DELETE;")
        .unwrap();
    seed
}

/// 七张专表各写几行。`user_counts` 的「已有词」是本机预先存在的键，用来验证只补缺失。
/// 黑名单不写：它只当清理指令，不随包、不铺回。
fn fill_learning_layer(c: &Connection) {
    let run = |sql: &str| c.execute(sql, []).unwrap();
    run("INSERT INTO learn_user_counts (text, count, updated_at) VALUES ('已有词', 100, 1)");
    run("INSERT INTO learn_user_counts (text, count, updated_at) VALUES ('新词甲', 7, 2)");
    run("INSERT INTO learn_user_counts (text, count, updated_at) VALUES ('新词乙', 3, 3)");
    run("INSERT INTO learn_user_pinyin_counts (text, pinyin, count, updated_at) VALUES ('的', 'de', 12, 1)");
    run("INSERT INTO learn_user_english_counts (word, count, updated_at) VALUES ('hello', 4, 1)");
    run("INSERT INTO learn_user_bigram_counts (prev, text, count, updated_at) VALUES ('我', '喜欢', 5, 1)");
    run("INSERT INTO learn_user_trigram_counts (prev2, prev1, text, count, updated_at) VALUES ('我', '知道', '你', 2, 1)");
    run("INSERT INTO learn_competition (layer, ctx, word, selects) VALUES (1, 'de', '的', 5)");
    run("INSERT INTO learn_competition_totals (layer, ctx, total) VALUES (1, 'de', 9)");
}

/// 按行读出一个二维结果，每格是 `Value`（比较时写 `Value::Integer(7)` 这样）。
fn rows_of(db: &Path, sql: &str) -> Vec<Vec<rusqlite::types::Value>> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn.prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| {
        (0..n)
            .map(|i| r.get::<_, rusqlite::types::Value>(i))
            .collect::<Result<Vec<_>, _>>()
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

/// 把 `Value::Text` 取成 String，其它类型打印出来（断言失败时好读）。
fn text_of(v: &rusqlite::types::Value) -> String {
    match v {
        rusqlite::types::Value::Text(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

/// 种子里的七张学习专表。
const LEARN_TABLES: &[&str] = &[
    "learn_user_counts",
    "learn_user_pinyin_counts",
    "learn_user_english_counts",
    "learn_user_bigram_counts",
    "learn_user_trigram_counts",
    "learn_competition",
    "learn_competition_totals",
];

/// ① 七张学习专表建在系统库一侧；用户侧只多两张新表。黑名单专表不再建。
#[test]
fn test_learning_tables_created_per_role() {
    let dir = temp_dir("schema");
    let dict_db = dir.join("dict.db");
    let user_db = dir.join("user.db");

    {
        let _s = Storage::open_split(&dict_db, &user_db).unwrap();
    }
    for t in LEARN_TABLES {
        assert!(table_exists(&dict_db, t), "dict.db 应有 {t}");
        assert!(!table_exists(&user_db, t), "user.db 不应有 {t}");
    }
    for t in ["user_x1dict_edits", "learning_spreaded"] {
        assert!(table_exists(&user_db, t), "user.db 应有 {t}");
        assert!(!table_exists(&dict_db, t), "dict.db 不应有 {t}");
    }

    // 合并模式（单库）：两类表都在同一个文件里
    let single = dir.join("single.db");
    {
        let _s = Storage::open(&single).unwrap();
    }
    for t in LEARN_TABLES {
        assert!(table_exists(&single, t), "单库应有 {t}");
    }
    for t in ["user_x1dict_edits", "learning_spreaded"] {
        assert!(table_exists(&single, t), "单库应有 {t}");
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// ② 系统词的四个写入口都把人工修正记进 user_x1dict_edits（分离模式下记录落
/// user.db，不落 dict.db）。
#[test]
fn test_x1dict_edits_are_recorded_for_every_manual_write() {
    let dir = temp_dir("edits");
    let dict_db = dir.join("dict.db");
    let user_db = dir.join("user.db");
    let w = |t: &str, p: &str, f: i64| X1DictWord {
        simplified: t.into(),
        pinyin: p.into(),
        freq: f,
        is_primary: true,
    };

    {
        let mut s = Storage::open_split(&dict_db, &user_db).unwrap();
        s.add_x1dict_word(&w("测试词", "ce shi ci", 500)).unwrap();
        // 同键改词频：仍是 op=1，词频换成新值
        s.update_x1dict_word("测试词", "ce shi ci", &w("测试词", "ce shi ci", 900))
            .unwrap();
        // 改读音：主键变了，旧读音记删除、新读音记存在
        s.update_x1dict_word("测试词", "ce shi ci", &w("测试词", "ce shi ci a", 900))
            .unwrap();
        s.add_x1dict_word(&w("多音例", "duo yin li", 300)).unwrap();
        s.add_x1dict_word(&w("多音例", "duo yin li a", 300))
            .unwrap();
        s.delete_x1dict_word_by_text("多音例").unwrap();
        // 删一个不存在的读音：也记删除（表达「这个读音不该出现」）
        s.delete_x1dict_word("不存在的词", "bu cun zai").unwrap();
    }

    let conn = Connection::open(&user_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT simplified, pinyin, op, freq FROM user_x1dict_edits ORDER BY simplified, pinyin")
        .unwrap();
    let rows: Vec<(String, String, i64, Option<i64>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("不存在的词".to_string(), "bu cun zai".to_string(), 0, None),
            ("多音例".to_string(), "duo yin li".to_string(), 0, None),
            ("多音例".to_string(), "duo yin li a".to_string(), 0, None),
            ("测试词".to_string(), "ce shi ci".to_string(), 0, None),
            (
                "测试词".to_string(),
                "ce shi ci a".to_string(),
                1,
                Some(900)
            ),
        ]
    );
    drop(stmt);
    drop(conn);
    assert!(
        !table_exists(&dict_db, "user_x1dict_edits"),
        "修正记录属于用户侧，不该出现在 dict.db"
    );

    // 合并模式（单库）：同一个文件里也记
    let single = dir.join("single.db");
    {
        let mut s = Storage::open(&single).unwrap();
        s.add_x1dict_word(&w("单库词", "dan ku ci", 100)).unwrap();
    }
    assert_eq!(count(&single, "user_x1dict_edits"), 1);

    std::fs::remove_dir_all(&dir).ok();
}

/// ③ 用户库的结构版本号不能动。调高之后，旧版程序一遇到新库就会把它改名隔离
/// 再重建（`schema_preflight` 的 Newer 分支）——终端用户降级安装时学习数据就没了。
/// 加表只登记进 `USER_EXPECTED_TABLES`，缺表由打开时的建表补齐。
#[test]
fn test_user_schema_version_is_not_bumped() {
    assert_eq!(crate::storage::schema::USER_SCHEMA_VERSION, 1);
    let expected = crate::storage::schema::USER_EXPECTED_TABLES;
    assert!(expected.contains(&"user_x1dict_edits"));
    assert!(expected.contains(&"learning_spreaded"));
}

/// ⑥ 铺回只补缺失：本机已有的键值不变，缺的键补进来；逐表顺序即铺回表顺序。
#[test]
fn test_spread_fills_missing_keys_without_touching_existing() {
    let dir = temp_dir("spread_fill");
    let seed = make_seed(&dir, Some("hash-a"), fill_learning_layer);
    let user_db = dir.join("user.db");
    {
        let s = Storage::open_split(dir.join("dict.db"), &user_db).unwrap();
        s.user()
            .execute(
                "INSERT INTO user_counts (text, count, updated_at) VALUES ('已有词', 2, 1)",
                [],
            )
            .unwrap();
    }

    let rep = spread_learning_layer(&seed, &user_db).unwrap();

    assert!(!rep.skipped, "种子有学习层、本机没铺过，应执行铺回");
    assert!(!rep.created_user_db, "user.db 已存在，不应新建");
    let order: Vec<&str> = SPREAD_TABLES.iter().map(|t| t.target).collect();
    assert_eq!(
        rep.inserted.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
        order,
        "逐表顺序即铺回表顺序"
    );
    let by_table: std::collections::HashMap<&str, usize> =
        rep.inserted.iter().map(|(t, n)| (*t, *n)).collect();
    for (table, n) in [
        ("user_counts", 2),
        ("user_pinyin_counts", 1),
        ("user_english_counts", 1),
        ("user_bigram_counts", 1),
        ("user_trigram_counts", 1),
        ("competition", 1),
        ("competition_totals", 1),
    ] {
        assert_eq!(by_table[table], n, "{table} 补入行数");
    }

    // 已有的键一个字节都没动；缺的两个键补了进来
    let counts = rows_of(
        &user_db,
        "SELECT text, count FROM user_counts ORDER BY text",
    );
    assert_eq!(counts.len(), 3);
    assert_eq!(counts[0][0], rusqlite::types::Value::Text("已有词".into()));
    assert_eq!(
        counts[0][1],
        rusqlite::types::Value::Integer(2),
        "已有的键值不变"
    );
    assert_eq!(counts[1][0], rusqlite::types::Value::Text("新词乙".into()));
    assert_eq!(counts[1][1], rusqlite::types::Value::Integer(3));
    assert_eq!(counts[2][0], rusqlite::types::Value::Text("新词甲".into()));
    assert_eq!(counts[2][1], rusqlite::types::Value::Integer(7));

    // 铺回水位：只记实际补入的键；键是各键列用 \u{1} 连接
    let marks = rows_of(
        &user_db,
        "SELECT table_name, key, value FROM learning_spreaded ORDER BY table_name, key",
    );
    assert_eq!(marks.len(), 8, "七张表共补入 8 行");
    assert!(marks.iter().any(|r| {
        text_of(&r[0]) == "user_counts"
            && text_of(&r[1]) == "新词甲"
            && r[2] == rusqlite::types::Value::Integer(7)
    }));
    assert!(
        !marks
            .iter()
            .any(|r| text_of(&r[0]) == "user_counts" && text_of(&r[1]) == "已有词"),
        "已有的键不记水位"
    );
    assert!(marks
        .iter()
        .any(|r| text_of(&r[0]) == "user_pinyin_counts" && text_of(&r[1]) == "的\u{1}de"));
    // 黑名单不铺回：种子与用户机器上都不带运行时名单
    assert_eq!(count(&user_db, "user_blacklist"), 0);
    assert!(!marks.iter().any(|r| text_of(&r[0]) == "user_blacklist"));

    std::fs::remove_dir_all(&dir).ok();
}

/// ⑦ 幂等：同一份种子铺两次，第二次跳过，表内容与记录逐值不变。
#[test]
fn test_spread_is_idempotent() {
    let dir = temp_dir("spread_twice");
    let seed = make_seed(&dir, Some("hash-a"), fill_learning_layer);
    let user_db = dir.join("user.db");
    {
        let _s = Storage::open_split(dir.join("dict.db"), &user_db).unwrap();
    }

    let first = spread_learning_layer(&seed, &user_db).unwrap();
    assert!(!first.skipped);
    let counts_before = rows_of(&user_db, "SELECT * FROM user_counts ORDER BY text");
    let meta_before = rows_of(
        &user_db,
        "SELECT key, value FROM db_meta WHERE key LIKE 'learning_spread%' ORDER BY key",
    );

    let second = spread_learning_layer(&seed, &user_db).unwrap();

    assert!(second.skipped, "版本一致，第二次应跳过");
    assert!(second.inserted.is_empty());
    assert_eq!(
        rows_of(&user_db, "SELECT * FROM user_counts ORDER BY text"),
        counts_before
    );
    assert_eq!(
        rows_of(
            &user_db,
            "SELECT key, value FROM db_meta WHERE key LIKE 'learning_spread%' ORDER BY key"
        ),
        meta_before
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// ⑧ 种子学习层版本变了（别的机器又交了数据）：补进新键，已有键照旧不动。
#[test]
fn test_spread_picks_up_new_version() {
    let dir = temp_dir("spread_ver");
    let user_db = dir.join("user.db");
    {
        let _s = Storage::open_split(dir.join("dict.db"), &user_db).unwrap();
    }
    let seed_v1 = make_seed(&dir.join("v1"), Some("hash-1"), |c| {
        c.execute(
            "INSERT INTO learn_user_counts (text, count, updated_at) VALUES ('词一', 5, 1)",
            [],
        )
        .unwrap();
    });
    let _ = spread_learning_layer(&seed_v1, &user_db).unwrap();
    assert_eq!(count(&user_db, "user_counts"), 1);

    let seed_v2 = make_seed(&dir.join("v2"), Some("hash-2"), |c| {
        c.execute(
            "INSERT INTO learn_user_counts (text, count, updated_at) VALUES ('词一', 50, 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO learn_user_counts (text, count, updated_at) VALUES ('词二', 6, 1)",
            [],
        )
        .unwrap();
    });
    let rep = spread_learning_layer(&seed_v2, &user_db).unwrap();

    assert!(!rep.skipped, "版本变了应重新铺");
    let added: usize = rep.inserted.iter().map(|(_, n)| n).sum();
    assert_eq!(added, 1, "只补进「词二」");
    let counts = rows_of(
        &user_db,
        "SELECT text, count FROM user_counts ORDER BY text",
    );
    assert_eq!(counts.len(), 2);
    assert_eq!(
        counts[0][1],
        rusqlite::types::Value::Integer(5),
        "已有键的值不动（只补缺失）"
    );
    assert_eq!(counts[1][1], rusqlite::types::Value::Integer(6));

    std::fs::remove_dir_all(&dir).ok();
}

/// 目录里的文件名清单（只列文件，不含子目录），排序后比较。
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// ⑨ 清空之后要能重铺：部署后的清空、词库工具的重置都会让行数变少，版本号没变。
#[test]
fn test_spread_reruns_after_tables_cleared() {
    let dir = temp_dir("spread_clear");
    let seed = make_seed(&dir, Some("hash-a"), fill_learning_layer);
    let user_db = dir.join("user.db");
    {
        let _s = Storage::open_split(dir.join("dict.db"), &user_db).unwrap();
    }
    let _ = spread_learning_layer(&seed, &user_db).unwrap();
    assert_eq!(count(&user_db, "user_counts"), 3);

    Connection::open(&user_db)
        .unwrap()
        .execute("DELETE FROM user_counts", [])
        .unwrap();
    assert_eq!(count(&user_db, "user_counts"), 0);

    let rep = spread_learning_layer(&seed, &user_db).unwrap();

    assert!(!rep.skipped, "行数变少应重铺，哪怕版本号没变");
    assert_eq!(count(&user_db, "user_counts"), 3, "清掉的行重新补齐");
    let mark = rows_of(
        &user_db,
        "SELECT value FROM learning_spreaded WHERE table_name='user_counts' AND key='新词甲'",
    );
    assert_eq!(
        mark[0][0],
        rusqlite::types::Value::Integer(7),
        "重铺覆盖水位，不累加"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// ⑪ 关闭开关：完全跳过，连 user.db 都不建。
#[test]
fn test_spread_disabled_by_switch() {
    let dir = temp_dir("spread_off");
    let seed = make_seed(&dir, Some("hash-a"), fill_learning_layer);
    let user_db = dir.join("data").join("user.db");

    let rep = crate::storage::learning_layer::spread_for_test(&seed, &user_db, false).unwrap();

    assert!(rep.skipped);
    assert_eq!(rep.reason, Some("X1_LEARNING_SPREAD=0"));
    assert!(!user_db.exists(), "关闭时不应新建 user.db");
    std::fs::remove_dir_all(&dir).ok();
}

/// 耗时探针（默认不跑）。跑法：
/// `cargo test -p x1core --release --lib spread_budget_probe -- --ignored --nocapture`
///
/// 两档数字的来历（实测，本探针的 68500 行约为当前真实规模的 5 倍）：
/// - **设计预算 100ms**：目标值。实测 116ms，超出；门控路径 1.2ms
///   （预算 5ms）。超出的部分是水位表的写入量——每补一行就多存一条记录，这部分
///   比目标表本身还贵（只写目标表 41ms，只记水位 64ms）。
/// - **启动硬线允许 130ms**：启动硬线 500ms 减基线 370ms。断言设在这一档。
///
/// 后备方案「超出预算就改成后台线程执行」走不通：引擎启动后的落盘
/// 以内存为准，会删掉它不知道的行，后台铺进去的行活不过下一次落盘。
#[test]
#[ignore]
fn spread_budget_probe() {
    use std::time::Instant;
    let dir = temp_dir("budget");
    let seed = make_seed(&dir, Some("budget"), |c| {
        c.execute_batch("BEGIN").unwrap();
        for i in 0..20000 {
            c.execute(
                "INSERT INTO learn_user_counts (text, count, updated_at) VALUES (?1, 3, 1)",
                rusqlite::params![format!("词{i}")],
            )
            .unwrap();
        }
        for i in 0..10000 {
            c.execute(
                "INSERT INTO learn_user_bigram_counts (prev, text, count, updated_at)
                 VALUES (?1, '喜欢', 3, 1)",
                rusqlite::params![format!("我{i}")],
            )
            .unwrap();
        }
        for i in 0..5000 {
            c.execute(
                "INSERT INTO learn_user_trigram_counts (prev2, prev1, text, count, updated_at)
                 VALUES ('我', ?1, '你', 2, 1)",
                rusqlite::params![format!("知道{i}")],
            )
            .unwrap();
        }
        for i in 0..20000 {
            c.execute(
                "INSERT INTO learn_competition (layer, ctx, word, selects) VALUES (1, ?1, '的', 5)",
                rusqlite::params![format!("de{i}")],
            )
            .unwrap();
        }
        for i in 0..8000 {
            c.execute(
                "INSERT INTO learn_competition_totals (layer, ctx, total) VALUES (1, ?1, 9)",
                rusqlite::params![format!("de{i}")],
            )
            .unwrap();
        }
        for i in 0..3000 {
            c.execute(
                "INSERT INTO learn_user_pinyin_counts (text, pinyin, count, updated_at)
                 VALUES (?1, 'de', 4, 1)",
                rusqlite::params![format!("字{i}")],
            )
            .unwrap();
        }
        for i in 0..2000 {
            c.execute(
                "INSERT INTO learn_user_english_counts (word, count, updated_at) VALUES (?1, 2, 1)",
                rusqlite::params![format!("w{i}")],
            )
            .unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
    });
    let user_db = dir.join("user.db");
    {
        let _s = Storage::open_split(dir.join("dict.db"), &user_db).unwrap();
    }

    let t0 = Instant::now();
    let full = spread_learning_layer(&seed, &user_db).unwrap();
    let full_ms = t0.elapsed().as_millis();
    assert!(!full.skipped);
    let total: usize = full.inserted.iter().map(|(_, n)| n).sum();

    let t1 = Instant::now();
    let again = spread_learning_layer(&seed, &user_db).unwrap();
    let gate_us = t1.elapsed().as_micros();
    assert!(again.skipped);

    eprintln!(
        "铺回耗时探针：全量 {total} 行 {full_ms} ms（设计预算 100，启动硬线允许 130）；门控路径 {gate_us} µs（预算 5000）"
    );
    assert!(
        full_ms <= 130,
        "全量铺回超出启动硬线允许的上限：{full_ms} ms"
    );
    assert!(gate_us <= 5000, "门控路径超出预算：{gate_us} µs");
    std::fs::remove_dir_all(&dir).ok();
}

/// ⑩ 新机器：user.db 不存在时自己建库——页大小 1024、带旧单库迁移标记。
/// 库函数不建目录（与迁移函数一致，由调用方保证）。
#[test]
fn test_spread_creates_user_db_with_small_pages_and_migration_marker() {
    let dir = temp_dir("spread_create");
    let seed = make_seed(&dir, Some("hash-a"), fill_learning_layer);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let user_db = dir.join("data").join("user.db");

    let rep = spread_learning_layer(&seed, &user_db).unwrap();

    assert!(!rep.skipped);
    assert!(rep.created_user_db, "user.db 不存在时应新建");
    let conn = Connection::open(&user_db).unwrap();
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap();
    assert_eq!(page_size, 1024, "新建库页大小必须是 1024");
    let marked: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM db_meta WHERE key='split_migrated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        marked, 1,
        "新建库要带迁移标记，否则清空后会误触发旧单库迁移"
    );
    assert_eq!(count(&user_db, "user_counts"), 3);

    std::fs::remove_dir_all(&dir).ok();
}

/// ⑫ 种子没有学习层：什么都不做，也不建 user.db（交给引擎去建）。
#[test]
fn test_spread_noop_when_seed_has_no_learning_layer() {
    let dir = temp_dir("spread_noop");
    let seed = make_seed(&dir, None, |_| {});
    let user_db = dir.join("nope").join("user.db");

    let rep = spread_learning_layer(&seed, &user_db).unwrap();

    assert!(rep.skipped);
    assert_eq!(rep.reason, Some("种子没有学习层"));
    assert!(!user_db.exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// ⑬ 种子只读：铺回前后种子文件逐字节不变，旁边不产生任何文件。
#[test]
fn test_spread_never_touches_seed_file() {
    let dir = temp_dir("spread_ro");
    let seed = make_seed(&dir, Some("hash-a"), fill_learning_layer);
    let seed_dir = seed.parent().unwrap().to_path_buf();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let before = std::fs::read(&seed).unwrap();
    let files_before = listing(&seed_dir);

    let _ = spread_learning_layer(&seed, &data.join("user.db")).unwrap();

    assert_eq!(
        std::fs::read(&seed).unwrap(),
        before,
        "种子文件必须逐字节不变"
    );
    assert_eq!(
        listing(&seed_dir),
        files_before,
        "种子旁边不能多出 -wal / -shm / -journal"
    );
    std::fs::remove_dir_all(&dir).ok();
}
