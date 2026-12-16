//! user_db_repage — 用户库页大小迁移工具（4096 → 1024，落盘写放大优化）
//!
//! 学习落盘每次触碰约 15 个页，WAL 模式下被改的页整页进预写日志、检查点再整页
//! 写回——写入量与页大小成正比（活库副本实测单次落盘 63KB → 31KB）。
//!
//! **只在部署期、输入法已停止时调用**（mac / Windows 部署链调同一个
//! exe）。不在引擎启动路径里做。新建的用户库直接以 1024 建库，
//! 本工具只处理存量库。
//!
//! 用法：
//! ```sh
//! cargo run -p x1core --release --bin user_db_repage -- <user.db>            # 迁移（幂等）
//! cargo run -p x1core --release --bin user_db_repage -- <user.db> --dry-run  # 只报告
//! cargo run -p x1core --release --bin user_db_repage -- --auto               # 部署链用：
//!     # 按 data_dir 指针定位当前生效的数据目录，自动找 user.db；合并/单库布局与
//!     # 没有用户库的目录直接跳过（新建库本来就以 1024 建，无需迁移）。
//! ```
//!
//! 退出码：0 = 已迁移 / 本就是目标页大小 / 无需迁移（合并布局、无用户库）；
//! 1 = 迁移失败（库已从备份恢复原样）；2 = 用法或前置条件不满足（库未做任何改动，
//! 包括定位不到默认数据目录）。迁移前在库同目录留 `<库名>.bak.repage-<时间戳>`
//! 一致性备份。

use std::path::{Path, PathBuf};
use x1core::storage::repage::{
    auto_target, repage_user_db, AutoTarget, RepageError, TARGET_PAGE_SIZE,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let auto = args.iter().any(|a| a == "--auto");
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();

    let usage = || {
        eprintln!("用法: user_db_repage <user.db> [--dry-run] / user_db_repage --auto [--dry-run]");
    };
    if auto && !paths.is_empty() {
        usage();
        std::process::exit(2);
    }
    let target: PathBuf = if auto {
        // 部署链入口：数据目录以 `data_dir.txt` 指针为权威（自定义目录时默认目录里
        // 留的是迁移前的旧库——不读指针会拿错路径）。只读解析，零副作用。
        let (dir, how) = match x1core::data_dir::resolve() {
            Ok(v) => v,
            Err(missing) => {
                println!("REPAGE changed=0 error=no_data_dir");
                eprintln!(
                    "user_db_repage: 定位不到默认数据目录（缺环境变量 {missing}）——请显式给库路径"
                );
                std::process::exit(2);
            }
        };
        println!(
            "REPAGE auto dir={} source={}",
            dir.display(),
            how.describe()
        );
        match auto_target(&dir) {
            AutoTarget::UserDb(p) => p,
            AutoTarget::MergedLayout => {
                println!("REPAGE changed=0 skipped=merged_layout");
                eprintln!("user_db_repage: 合并/单库布局，无需迁移（只迁移独立用户库）");
                return;
            }
            AutoTarget::Missing => {
                println!("REPAGE changed=0 skipped=no_user_db");
                eprintln!("user_db_repage: 数据目录里没有 user.db，无需迁移");
                return;
            }
        }
    } else {
        if paths.len() != 1 {
            usage();
            std::process::exit(2);
        }
        PathBuf::from(paths[0])
    };
    let path = target.as_path();

    if dry_run {
        // 只读探测：不建文件、不改库。
        let probe = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        );
        let conn = match probe {
            Ok(c) => c,
            Err(e) => {
                println!("REPAGE dry-run changed=0 error={e}");
                eprintln!("user_db_repage: 打不开 {}: {e}", path.display());
                std::process::exit(2);
            }
        };
        let ps: i64 = conn
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap_or(0);
        let merged: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='x1dict_words')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        println!(
            "REPAGE dry-run changed=0 page_size={ps} target={TARGET_PAGE_SIZE} need_repage={} merged_layout={merged}",
            ps != TARGET_PAGE_SIZE
        );
        return;
    }

    match repage_user_db(path) {
        Ok(report) => {
            let backup = report
                .backup
                .as_ref()
                .map(|b| b.display().to_string())
                .unwrap_or_default();
            println!(
                "REPAGE changed={} from={} to={} tables={} backup={backup}",
                u8::from(report.changed),
                report.from_page_size,
                report.to_page_size,
                report.tables.len()
            );
            if report.changed {
                eprintln!(
                    "user_db_repage: 页大小 {} → {}（备份 {}）",
                    report.from_page_size,
                    report.to_page_size,
                    Path::new(&backup)
                        .file_name()
                        .map(|n| n.to_string_lossy())
                        .unwrap_or_default()
                );
            } else {
                eprintln!("user_db_repage: 页大小已是 {TARGET_PAGE_SIZE}，无需迁移");
            }
        }
        Err(RepageError::Refused(m)) => {
            println!("REPAGE changed=0 error=refused");
            eprintln!("user_db_repage: {m}");
            std::process::exit(2);
        }
        Err(e) => {
            println!("REPAGE changed=0 error=failed");
            eprintln!("user_db_repage: {e}");
            std::process::exit(1);
        }
    }
}
