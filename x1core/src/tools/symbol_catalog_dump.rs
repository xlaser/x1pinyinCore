//! symbol_catalog_dump — 生成符号/表情面板的 C++ 头文件。
//!
//! 用法（仓库根目录）：
//! ```sh
//! cargo run -p x1core --release --bin symbol_catalog_dump > palette_catalog.inc
//! ```
//!
//! 输出由前端面板 include（`CatalogItem/CatalogGroup/CatalogTab` 结构在面板侧定义）。
//! 改了表情表、符号表或分组后必须重新生成；
//! `x1core::catalog::test_palette_catalog_inc_is_up_to_date` 守护生成物不过期。

fn main() {
    print!("{}", x1core::catalog::cpp_header());
}
