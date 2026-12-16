//! 落盘写放大守护：守住「单次学习落盘的预写日志增量」上限。
//!
//! 背景：实测输入法 6 天写了 1.86GB——不是日志 / 统计（都已关），而是学习数据
//! 落盘：选词后 2s 即落盘，每次落盘约 10 个小事务，WAL 模式下每个事务至少把
//! 所在数据页 + 索引页（各 4KB）整页重写。本测试防止有人把 diff 落盘改回全量
//! 快照（此前每次 1-2MB），或给 `flush` 加新的每次必写的大表。
//!
//! 量法：种子副本上逐次 `commit` + `flush`，读 `<db>-wal` 文件大小。总写入远小于
//! 自动检查点阈值（2000 页）时 WAL 只增不减，增量即累计写入的页字节。

use super::tests_query::{seed_copy, seed_copy_cleanup};

const WORDS: [(&str, &str, &str); 20] = [
    ("jintian", "今天", "jin tian"),
    ("mingtian", "明天", "ming tian"),
    ("women", "我们", "wo men"),
    ("juede", "觉得", "jue de"),
    ("shijian", "时间", "shi jian"),
    ("gongzuo", "工作", "gong zuo"),
    ("xihuan", "喜欢", "xi huan"),
    ("zhidao", "知道", "zhi dao"),
    ("wenti", "问题", "wen ti"),
    ("yijing", "已经", "yi jing"),
    ("haishi", "还是", "hai shi"),
    ("keyi", "可以", "ke yi"),
    ("xianzai", "现在", "xian zai"),
    ("zhege", "这个", "zhe ge"),
    ("yinwei", "因为", "yin wei"),
    ("suoyi", "所以", "suo yi"),
    ("danshi", "但是", "dan shi"),
    ("ruguo", "如果", "ru guo"),
    ("feichang", "非常", "fei chang"),
    ("bangzhu", "帮助", "bang zhu"),
];

#[test]
fn test_flush_wal_write_amplification_ceiling() {
    let db = seed_copy("flush_io");
    // SQLite 的预写日志固定是「<db 路径>-wal」（seed_copy 的副本无扩展名，
    // 不能用 with_extension——那会得到不存在路径，读数恒 0 让断言假通过）。
    let wal = std::path::PathBuf::from(format!("{db}-wal"));
    let size = || std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    let mut engine = super::Engine::new_with_db(&db).expect("seed db");

    // 空闲落盘不写：没有脏数据时 flush 必须早退，不得产生预写日志。
    engine.flush().expect("idle flush");
    let idle = size();
    engine.flush().expect("idle flush 2");
    assert_eq!(size(), idle, "无脏数据的 flush 不得产生预写日志");

    const N: usize = 30;
    let start = size();
    for i in 0..N {
        let (inp, txt, py) = WORDS[i % WORDS.len()];
        engine.commit(inp, txt, Some(py), true);
        engine.flush().expect("flush");
    }
    let per = (size() - start) as f64 / N as f64;
    println!("flush wal bytes per commit+flush: {per:.0}");
    // 防假通过：学习落盘必然写预写日志；读数恒 0 说明 WAL 路径算错或 flush
    // 根本没落盘（后者会让用户学习数据只在内存里）。
    assert!(
        size() > start,
        "N 次提交+落盘后 WAL 必须增长（读数恒 0 = 量错了）"
    );
    // 活库副本实测：合并 db_meta 三键前 ≈ 63KB/次（≈15 帧），之后更低。上限留
    // 充足余量（覆盖单库 / 双库、表满度差异），只拦数量级回归——全量快照是 MB 级。
    assert!(
        per < 120.0 * 1024.0,
        "单次落盘预写日志 {per:.0}B，超过 120KB 上限（diff 落盘退化成全量快照？）"
    );
    drop(engine);
    seed_copy_cleanup(&db);
}

/// 页大小是单次落盘写入量的决定因素：同一份种子、同一组提交，
/// 1024 页的用户库每次落盘的预写日志必须明显小于旧默认 4096 页的库。
/// 守护「新建用户库以 1024 建库」这条链不被悄悄改回默认（例如有人在
/// `journal_mode=WAL` 之后才设页大小——那样设置无效，库会静默回到 4096）。
#[test]
fn test_flush_wal_1024_page_user_db_writes_less_than_4096() {
    let dict = seed_copy("flush_io_ps");
    let dir = std::path::Path::new(&dict).parent().unwrap().to_path_buf();

    let run = |tag: &str, legacy_4096: bool| -> f64 {
        let user = dir.join(format!(
            "flush_io_user_{tag}_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        if legacy_4096 {
            // 旧默认页大小的空用户库（= 迁移前的存量库形态）。
            let c = rusqlite::Connection::open(&user).expect("create legacy");
            c.execute_batch(crate::storage::Storage::SCHEMA_USER)
                .expect("legacy schema");
        }
        let mut engine =
            super::Engine::open_split(&dict, user.to_str().unwrap()).expect("open_split");
        let wal = std::path::PathBuf::from(format!("{}-wal", user.display()));
        let size = || std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        engine.flush().expect("idle flush");
        let start = size();
        const N: usize = 30;
        for i in 0..N {
            let (inp, txt, py) = WORDS[i % WORDS.len()];
            engine.commit(inp, txt, Some(py), true);
            engine.flush().expect("flush");
        }
        let per = (size() - start) as f64 / N as f64;
        drop(engine);
        for p in [
            user.clone(),
            std::path::PathBuf::from(format!("{}-wal", user.display())),
            std::path::PathBuf::from(format!("{}-shm", user.display())),
        ] {
            let _ = std::fs::remove_file(p);
        }
        per
    };

    let per_4096 = run("legacy", true);
    let per_1024 = run("small", false);
    println!("flush wal bytes per commit+flush: 4096页={per_4096:.0} 1024页={per_1024:.0}");
    assert!(
        per_4096 > 0.0 && per_1024 > 0.0,
        "两种库都必须真的写了预写日志"
    );
    assert!(
        per_1024 < per_4096 * 0.8,
        "1024 页用户库的单次落盘写入应明显小于 4096 页（{per_1024:.0} vs {per_4096:.0} B）——\
         新建用户库的页大小设置可能失效了"
    );
    seed_copy_cleanup(&dict);
}
