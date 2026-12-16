//! 组词规则标定扫描（仅标定用，不进产品链路）。
//!
//! 用法：pattern_scan <db> <inputs.txt> [--off]
//! 逐行读输入（`#` 开头与空行跳过），打印 `输入<TAB>首选文本`。
//! 默认强制打开规则（标定臂）；`--off` 是关闭臂（对照）。
//!
//! 为什么要它：标定要在同一份库上扫 bonus 网格，常规调试工具只认仓库种子与活库；
//! 这里直接吃任意副本，且能显式切开关。

use std::io::{BufRead, BufReader};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("用法：pattern_scan <db> <inputs.txt> [--off]");
        std::process::exit(2);
    }
    // 不传开关时沿用引擎默认（这才是产品路径）；--off / --on 用于对照臂。
    let off = args.iter().any(|a| a == "--off");
    let forced_on = args.iter().any(|a| a == "--on");
    let mut engine = x1core::engine::Engine::new_with_db(&args[0]).expect("open db");
    if off {
        engine.set_pattern_enabled(false);
    } else if forced_on {
        engine.set_pattern_enabled(true);
    }
    let file = std::fs::File::open(&args[1]).expect("open inputs");
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { continue };
        let input = line.trim();
        if input.is_empty() || input.starts_with('#') {
            continue;
        }
        engine.clear_context();
        let top = engine
            .process(input)
            .first()
            .map(|c| c.text.to_string())
            .unwrap_or_default();
        println!("{input}\t{top}");
    }
}
