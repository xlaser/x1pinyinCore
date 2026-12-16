//! 扩展词库 FFI。
//!
//! mac 进程内引擎的管理入口，加上重算子进程调用的纯函数入口 `x1_ext_rebuild`。
//! Windows 不经本模块（设置程序直连数据库 + 一条通知）。
//!
//! 约定：返回字符串的一律是 UTF-8，调用方用 `x1_string_free` 释放；失败返回 NULL 或 -1。

use alloc::ffi::CString;
use alloc::string::String;
use core::ffi::c_char;

use super::{c_str_to_str, guard, parse_user_word_json, push_json_escaped, X1Engine};
use crate::engine::ExtDictState;
use crate::storage::ext_cache;
use crate::storage::ext_dict::ext_db_path;

/// 字符串 → C 字符串；含 NUL 时返回 NULL（正常数据不会）。
fn to_cstr(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(c) => c.into_raw(),
        Err(_) => core::ptr::null_mut(),
    }
}

/// 写一个可为空的整数字段：`,"key":123` 或 `,"key":null`。
fn push_opt_i64(out: &mut String, key: &str, v: Option<i64>) {
    out.push_str(&alloc::format!(",\"{key}\":"));
    match v {
        Some(n) => out.push_str(&n.to_string()),
        None => out.push_str("null"),
    }
}

/// 写一个可为空的字符串字段。
fn push_opt_str(out: &mut String, key: &str, v: Option<&str>) {
    out.push_str(&alloc::format!(",\"{key}\":"));
    match v {
        Some(s) => {
            out.push('"');
            push_json_escaped(out, s);
            out.push('"');
        }
        None => out.push_str("null"),
    }
}

/// 重算扩展词库合并基底（给独立子进程调用）。**不创建引擎、不碰 user.db**。
///
/// 返回 0 = 成功写出合并文件；1 = 没有可合并的（没有打开着且有词的分类，或系统词库
/// 没有缓存键），什么也没写；-1 = 失败。
///
/// # Safety
/// `data_dir` 必须是有效的 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_ext_rebuild(data_dir: *const c_char) -> i32 {
    let Some(dir) = c_str_to_str(data_dir) else {
        return -1;
    };
    guard("x1_ext_rebuild", -1, || {
        let dict_db = std::path::Path::new(dir).join("dict.db");
        match ext_cache::rebuild(&dict_db, &ext_db_path(&dict_db)) {
            Ok(Some(_)) => 0,
            Ok(None) => 1,
            Err(e) => {
                eprintln!("[ext] 重算合并基底失败: {e}");
                -1
            }
        }
    })
}

/// 把返回 `Result<(), _>` 的扩展词库修改操作映射成 0 / -1，并统一加上 panic 护栏。
macro_rules! ext_call {
    ($ptr:expr, $name:literal, $body:expr) => {{
        if $ptr.is_null() {
            return -1;
        }
        let engine = &mut (*$ptr).inner;
        guard($name, -1, || match $body(engine) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[ext] {}: {}", $name, e);
                -1
            }
        })
    }};
}

/// 重算完成后调用：让打字用的基底换成新的合并文件，同时保留未落盘的学习增量。
/// 返回 0 = 已切到合并基底；1 = 已重选基底，但合并文件还没就位；-1 = 失败。
///
/// # Safety
/// `ptr` 必须是有效引擎指针，且遵守 FFI 的单线程契约。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_reload_x1dict_base(ptr: *mut X1Engine) -> i32 {
    if ptr.is_null() {
        return -1;
    }
    let engine = &mut (*ptr).inner;
    guard("x1_engine_reload_x1dict_base", -1, || {
        if engine.reload_x1dict_base() {
            0
        } else {
            1
        }
    })
}

/// 扩展词库状态：`{"state":"off"|"active"|"pending","rebuildPending":false}`。
/// 返回字符串由调用方用 `x1_string_free` 释放；空指针或字符串含 NUL 时返回 NULL。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_state(ptr: *const X1Engine) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &(*ptr).inner;
    let json = guard(
        "x1_engine_ext_state",
        String::from("{\"state\":\"off\",\"rebuildPending\":false}"),
        || {
            let state = match engine.ext_dict_state() {
                ExtDictState::Off => "off",
                ExtDictState::Active => "active",
                ExtDictState::Pending => "pending",
            };
            let pending = engine.ext_rebuild_pending();
            alloc::format!("{{\"state\":\"{state}\",\"rebuildPending\":{pending}}}")
        },
    );
    to_cstr(json)
}

/// 用户词库的词数与上限：`{"count":N,"limit":10000,"exceeded":false}`。
/// 返回字符串由调用方用 `x1_string_free` 释放；`ptr` 为 NULL 时返回 NULL。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_user_words_limit(ptr: *const X1Engine) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &(*ptr).inner;
    let json = guard(
        "x1_engine_user_words_limit",
        String::from("{\"count\":0,\"limit\":10000,\"exceeded\":false}"),
        || {
            let (count, limit) = engine.user_words_limit_state();
            alloc::format!(
                "{{\"count\":{count},\"limit\":{limit},\"exceeded\":{}}}",
                count > limit
            )
        },
    );
    to_cstr(json)
}

/// 全部分类，按创建顺序返回 JSON 数组；读取失败时返回 `[]`。
/// 返回字符串由调用方用 `x1_string_free` 释放。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_categories(ptr: *const X1Engine) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &(*ptr).inner;
    let json = guard(
        "x1_engine_ext_categories",
        String::from("[]"),
        || match engine.ext_categories() {
            Ok(categories) => {
                let mut out = String::from("[");
                for (i, c) in categories.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&alloc::format!("{{\"id\":{},\"name\":\"", c.id));
                    push_json_escaped(&mut out, &c.name);
                    out.push_str(&alloc::format!(
                        "\",\"enabled\":{},\"version\":{},\"isAuto\":{}",
                        c.enabled,
                        c.version,
                        c.auto_kind.is_some()
                    ));
                    push_opt_str(&mut out, "sourceName", c.source_name.as_deref());
                    out.push_str(&alloc::format!(",\"wordCount\":{}}}", c.word_count));
                }
                out.push(']');
                out
            }
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_categories: {e}");
                String::from("[]")
            }
        },
    );
    to_cstr(json)
}

/// 新建分类，返回新分类 id；空指针、无效 UTF-8、空名字或数据库错误返回 -1。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`name` 必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_category_create(
    ptr: *mut X1Engine,
    name: *const c_char,
) -> i64 {
    if ptr.is_null() || name.is_null() {
        return -1;
    }
    let engine = &mut (*ptr).inner;
    let name = match c_str_to_str(name) {
        Some(s) => s,
        None => return -1,
    };
    guard("x1_engine_ext_category_create", -1, || {
        match engine.ext_category_create(name) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_category_create: {e}");
                -1
            }
        }
    })
}

/// 分类改名，成功返回 0，失败返回 -1；改名不触发扩展词库重算。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`name` 必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_category_rename(
    ptr: *mut X1Engine,
    id: i64,
    name: *const c_char,
) -> i32 {
    if ptr.is_null() || name.is_null() {
        return -1;
    }
    let name = match c_str_to_str(name) {
        Some(s) => s,
        None => return -1,
    };
    ext_call!(
        ptr,
        "x1_engine_ext_category_rename",
        |e: &mut crate::engine::Engine| e.ext_category_rename(id, name)
    )
}

/// 打开或关闭分类，`enabled` 非 0 表示打开；成功返回 0，失败返回 -1。
/// 成功后更新目标合并键，由调用方安排后台重算。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_category_set_enabled(
    ptr: *mut X1Engine,
    id: i64,
    enabled: i32,
) -> i32 {
    ext_call!(
        ptr,
        "x1_engine_ext_category_set_enabled",
        |e: &mut crate::engine::Engine| e.ext_category_set_enabled(id, enabled != 0)
    )
}

/// 删除分类及其全部词条，成功返回 0，失败返回 -1，并更新目标合并键。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_category_delete(ptr: *mut X1Engine, id: i64) -> i32 {
    ext_call!(
        ptr,
        "x1_engine_ext_category_delete",
        |e: &mut crate::engine::Engine| e.ext_category_delete(id)
    )
}

/// 清空分类里的词但保留分类，成功返回 0，失败返回 -1，并更新目标合并键。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_category_clear(ptr: *mut X1Engine, id: i64) -> i32 {
    ext_call!(
        ptr,
        "x1_engine_ext_category_clear",
        |e: &mut crate::engine::Engine| e.ext_category_clear(id)
    )
}

/// 按导入顺序返回一页词条：`[{"text":"..","pinyin":"..","srcFreq":123}]`。
/// `filter` 可为 NULL；`srcFreq` 没有值时为 `null`。读取失败返回 `[]`。
/// 返回字符串由调用方用 `x1_string_free` 释放。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`filter` 可为 NULL，否则必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_words_page(
    ptr: *const X1Engine,
    category_id: i64,
    filter: *const c_char,
    limit: usize,
    offset: usize,
) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &(*ptr).inner;
    let filter = c_str_to_str(filter);
    let json = guard(
        "x1_engine_ext_words_page",
        String::from("[]"),
        || match engine.ext_words_page(category_id, filter, limit, offset) {
            Ok(words) => {
                let mut out = String::from("[");
                for (i, w) in words.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"text\":\"");
                    push_json_escaped(&mut out, &w.simplified);
                    out.push_str("\",\"pinyin\":\"");
                    push_json_escaped(&mut out, &w.pinyin);
                    out.push('"');
                    push_opt_i64(&mut out, "srcFreq", w.src_freq);
                    out.push('}');
                }
                out.push(']');
                out
            }
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_words_page: {e}");
                String::from("[]")
            }
        },
    );
    to_cstr(json)
}

/// 返回分类里符合 `filter` 的词条数；`filter` 可为 NULL，失败返回 -1。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`filter` 可为 NULL，否则必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_words_count(
    ptr: *const X1Engine,
    category_id: i64,
    filter: *const c_char,
) -> i64 {
    if ptr.is_null() {
        return -1;
    }
    let engine = &(*ptr).inner;
    guard("x1_engine_ext_words_count", -1, || {
        match engine.ext_words_count(category_id, c_str_to_str(filter)) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_words_count: {e}");
                -1
            }
        }
    })
}

/// 从分类里批量删词。`keys_json` 形如 `[{"text":"..","pinyin":".."}]`。
/// 返回实际删除条数；重复删除返回 0，参数或数据库错误返回 -1。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`keys_json` 必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_words_delete(
    ptr: *mut X1Engine,
    category_id: i64,
    keys_json: *const c_char,
) -> i32 {
    if ptr.is_null() || keys_json.is_null() {
        return -1;
    }
    let engine = &mut (*ptr).inner;
    let keys_json = match c_str_to_str(keys_json) {
        Some(s) => s,
        None => return -1,
    };
    let Ok(entries) = parse_user_word_json(keys_json) else {
        return -1;
    };
    let keys: Vec<(String, String)> = entries.into_iter().map(|(t, p, _)| (t, p)).collect();
    guard("x1_engine_ext_words_delete", -1, || {
        match engine.ext_words_delete(category_id, &keys) {
            Ok(n) => n as i32,
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_words_delete: {e}");
                -1
            }
        }
    })
}

/// 导入前预览（确认框用）。`category_id <= 0` 表示不比对分类内重复。
/// 成功返回 `{"ok":true,...}`，失败返回 `{"ok":false,"error":".."}`。
/// 返回字符串由调用方用 `x1_string_free` 释放。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`tsv` 必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_import_preview(
    ptr: *const X1Engine,
    tsv: *const c_char,
    category_id: i64,
) -> *mut c_char {
    if ptr.is_null() || tsv.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &(*ptr).inner;
    let tsv = match c_str_to_str(tsv) {
        Some(s) => s,
        None => return core::ptr::null_mut(),
    };
    let cat = (category_id > 0).then_some(category_id);
    let json = guard(
        "x1_engine_ext_import_preview",
        String::from("{\"ok\":false,\"error\":\"内部错误\"}"),
        || {
            match engine.ext_import_preview(tsv, cat) {
            Ok(p) => alloc::format!(
                "{{\"ok\":true,\"accepted\":{},\"skipped\":{},\"dupSystem\":{},\"alreadyPresent\":{},\"toInsert\":{}}}",
                p.accepted,
                p.skipped,
                p.dup_system,
                p.already_present,
                p.to_insert()
            ),
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_import_preview: {e}");
                let mut out = String::from("{\"ok\":false,\"error\":\"");
                push_json_escaped(&mut out, &e.to_string());
                out.push_str("\"}");
                out
            }
        }
        },
    );
    to_cstr(json)
}

/// 导入 TSV 到指定分类；不会为不存在的分类自动建类。
/// `source_name` 可为 NULL；成功或失败均返回含 `ok` 字段的 JSON 字符串。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`tsv` 必须是有效 UTF-8 C 字符串；
/// `source_name` 可为 NULL，否则必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_import(
    ptr: *mut X1Engine,
    category_id: i64,
    tsv: *const c_char,
    source_name: *const c_char,
) -> *mut c_char {
    if ptr.is_null() || tsv.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &mut (*ptr).inner;
    let tsv = match c_str_to_str(tsv) {
        Some(s) => s,
        None => return core::ptr::null_mut(),
    };
    let source = c_str_to_str(source_name);
    let json = guard(
        "x1_engine_ext_import",
        String::from("{\"ok\":false,\"error\":\"内部错误\"}"),
        || match engine.ext_import(category_id, tsv, source) {
            Ok(r) => alloc::format!(
                "{{\"ok\":true,\"categoryId\":{},\"imported\":{},\"skipped\":{}}}",
                r.category_id,
                r.imported,
                r.skipped
            ),
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_import: {e}");
                let mut out = String::from("{\"ok\":false,\"error\":\"");
                push_json_escaped(&mut out, &e.to_string());
                out.push_str("\"}");
                out
            }
        },
    );
    to_cstr(json)
}

/// 导出一个分类为三列 TSV（词、读音、导入时频率）；读取失败返回空字符串。
/// 返回字符串由调用方用 `x1_string_free` 释放。
///
/// # Safety
/// `ptr` 必须是有效引擎指针。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_ext_export(
    ptr: *const X1Engine,
    category_id: i64,
) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &(*ptr).inner;
    let text = guard("x1_engine_ext_export", String::new(), || {
        match engine.ext_export_tsv(category_id) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[ext] x1_engine_ext_export: {e}");
                String::new()
            }
        }
    });
    to_cstr(text)
}

/// 一键转存用户词到扩展词库；`date_label` 是分类名里的日期，NULL 表示用 UTC 日期。
/// 引擎会先备份用户词库并核对条数，核对通过才清空用户词。
/// 成功返回 `{"ok":true,"moved":N,"backupPath":".."}`，失败返回带 `error` 的 JSON。
///
/// # Safety
/// `ptr` 必须是有效引擎指针；`date_label` 可为 NULL，否则必须是有效 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn x1_engine_migrate_user_words_to_ext(
    ptr: *mut X1Engine,
    date_label: *const c_char,
) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let engine = &mut (*ptr).inner;
    let label = c_str_to_str(date_label);
    let json = guard(
        "x1_engine_migrate_user_words_to_ext",
        String::from("{\"ok\":false,\"error\":\"内部错误\"}"),
        || match engine.migrate_user_words_to_ext(label) {
            Ok(r) => {
                let mut out =
                    alloc::format!("{{\"ok\":true,\"moved\":{},\"backupPath\":\"", r.moved);
                push_json_escaped(&mut out, &r.backup_path.to_string_lossy());
                out.push_str("\"}");
                out
            }
            Err(e) => {
                eprintln!("[ext] x1_engine_migrate_user_words_to_ext: {e}");
                let mut out = String::from("{\"ok\":false,\"error\":\"");
                push_json_escaped(&mut out, &e.to_string());
                out.push_str("\"}");
                out
            }
        },
    );
    to_cstr(json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::ffi::CString;
    use core::ffi::{c_char, CStr};

    unsafe fn take(p: *mut c_char) -> String {
        assert!(!p.is_null(), "FFI 返回了空指针");
        let s = CStr::from_ptr(p).to_string_lossy().into_owned();
        super::super::x1_string_free(p);
        s
    }

    fn test_dir(tag: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            crate::test_tmp::dir().join(format!("x1_ext_ffi_{tag}_{}_{}", std::process::id(), seq));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 数据目录 + 种子副本（`x1_engine_new_split` 会读种子，不能直接用仓库的）。
    fn make_split(tag: &str) -> (std::path::PathBuf, CString, CString) {
        let dir = test_dir(tag);
        let seed = dir.join("seed.db");
        std::fs::copy(
            std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/assets"))
                .join("x1pinyin.db"),
            &seed,
        )
        .unwrap();
        let d = CString::new(dir.to_str().unwrap()).unwrap();
        let s = CString::new(seed.to_str().unwrap()).unwrap();
        (dir.clone(), d, s)
    }

    #[test]
    fn ext_ffi_end_to_end_on_split_layout() {
        let (dir, d, s) = make_split("e2e");
        unsafe {
            // 先把数据目录铺开（系统词库就位），之后才能重算
            let ptr = super::super::split::x1_engine_new_split(d.as_ptr(), s.as_ptr());
            assert!(!ptr.is_null());
            // 没有打开的分类：重算无事可做
            assert_eq!(x1_ext_rebuild(d.as_ptr()), 1);
            assert_eq!(take(x1_engine_ext_categories(ptr)), "[]");
            assert_eq!(
                take(x1_engine_ext_state(ptr)),
                "{\"state\":\"off\",\"rebuildPending\":false}"
            );

            let name = CString::new("ffi 分类").unwrap();
            let cat = x1_engine_ext_category_create(ptr, name.as_ptr());
            assert!(cat > 0);

            // 空分类：不触发重算
            assert_eq!(
                take(x1_engine_ext_state(ptr)),
                "{\"state\":\"off\",\"rebuildPending\":false}"
            );

            let tsv = CString::new("凼塅壅\tdang di yong\t7\n错位词\tcuo wei\t1\n").unwrap();
            let preview = take(x1_engine_ext_import_preview(ptr, tsv.as_ptr(), cat));
            assert_eq!(
                preview,
                "{\"ok\":true,\"accepted\":1,\"skipped\":1,\"dupSystem\":0,\"alreadyPresent\":0,\"toInsert\":1}"
            );
            let imported = take(x1_engine_ext_import(
                ptr,
                cat,
                tsv.as_ptr(),
                core::ptr::null(),
            ));
            assert_eq!(
                imported,
                "{\"ok\":true,\"categoryId\":1,\"imported\":1,\"skipped\":1}"
            );
            assert_eq!(
                take(x1_engine_ext_state(ptr)),
                "{\"state\":\"pending\",\"rebuildPending\":true}"
            );

            // 合并文件还没算：切换返回 1（已重选基底，但没切到合并基底上）
            assert_eq!(x1_engine_reload_x1dict_base(ptr), 1);
            // 重算（= 子进程做的事）→ 0；再切换 → 0
            assert_eq!(x1_ext_rebuild(d.as_ptr()), 0);
            assert_eq!(x1_engine_reload_x1dict_base(ptr), 0);
            assert_eq!(
                take(x1_engine_ext_state(ptr)),
                "{\"state\":\"active\",\"rebuildPending\":false}"
            );

            // 词条页与导出
            let page = take(x1_engine_ext_words_page(ptr, cat, core::ptr::null(), 10, 0));
            assert_eq!(
                page,
                "[{\"text\":\"凼塅壅\",\"pinyin\":\"dang di yong\",\"srcFreq\":7}]"
            );
            assert_eq!(x1_engine_ext_words_count(ptr, cat, core::ptr::null()), 1);
            assert_eq!(
                x1_engine_ext_words_count(ptr, cat, CString::new("dangdiyong").unwrap().as_ptr()),
                1
            );
            assert_eq!(
                take(x1_engine_ext_export(ptr, cat)),
                "凼塅壅\tdang di yong\t7\n"
            );

            // 导入到不存在的分类：报错，不悄悄建一个
            let bad = take(x1_engine_ext_import(
                ptr,
                9999,
                tsv.as_ptr(),
                core::ptr::null(),
            ));
            assert!(
                bad.starts_with("{\"ok\":false,\"error\":\"分类 9999 不存在\"}"),
                "{bad}"
            );

            // 用户词库上限状态
            assert_eq!(
                take(x1_engine_user_words_limit(ptr)),
                "{\"count\":0,\"limit\":10000,\"exceeded\":false}"
            );

            // 关掉这个分类 → 没有可合并的了 → 切换回到纯系统词库基底
            assert_eq!(x1_engine_ext_category_set_enabled(ptr, cat, 0), 0);
            assert_eq!(
                take(x1_engine_ext_state(ptr)),
                "{\"state\":\"off\",\"rebuildPending\":true}",
                "基底还停在合并基底上，需要切回去"
            );
            assert_eq!(x1_ext_rebuild(d.as_ptr()), 1);
            assert_eq!(x1_engine_reload_x1dict_base(ptr), 1);
            assert_eq!(
                take(x1_engine_ext_state(ptr)),
                "{\"state\":\"off\",\"rebuildPending\":false}"
            );

            // 删掉分类里唯一的词：返回 1；再删：0
            assert_eq!(x1_engine_ext_category_set_enabled(ptr, cat, 1), 0);
            let keys = CString::new("[{\"text\":\"凼塅壅\",\"pinyin\":\"dang di yong\"}]").unwrap();
            assert_eq!(x1_engine_ext_words_delete(ptr, cat, keys.as_ptr()), 1);
            assert_eq!(x1_engine_ext_words_delete(ptr, cat, keys.as_ptr()), 0);

            assert_eq!(x1_engine_ext_category_rename(ptr, cat, name.as_ptr()), 0);
            assert_eq!(x1_engine_ext_category_delete(ptr, cat), 0);
            assert_eq!(x1_engine_ext_category_delete(ptr, cat), -1);
            assert!(take(x1_engine_ext_categories(ptr)) == "[]");
            super::super::x1_engine_free(ptr);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ext_ffi_import_user_dict_returns_minus_two_over_limit() {
        let (_dir, d, s) = make_split("limit");
        unsafe {
            let ptr = super::super::split::x1_engine_new_split(d.as_ptr(), s.as_ptr());
            assert!(!ptr.is_null());
            // 直接写库把用户词库填到 9000（上限逻辑在引擎层测过了，这里只验返回值的映射）
            {
                let engine = &mut (*ptr).inner;
                let mut fill: Vec<(String, String, u32)> = Vec::new();
                engine
                    .storage
                    .as_ref()
                    .unwrap()
                    .for_each_trie_word(|pinyin, text, _, _| {
                        let n = text.chars().count();
                        if fill.len() < 9_000
                            && (2..=3).contains(&n)
                            && text.chars().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                            && pinyin.split_whitespace().count() == n
                        {
                            fill.push((text.to_string(), pinyin.to_string(), 1));
                        }
                        Ok(())
                    })
                    .unwrap();
                engine
                    .storage
                    .as_mut()
                    .unwrap()
                    .import_user_words(&fill, false)
                    .unwrap();
                engine.reload_user_state().unwrap();
            }
            // 再导入 1500 个新词：三个字各配一个固定音节，12×12×12 种组合取前 1500 个
            const POOL: [(&str, &str); 12] = [
                ("凼", "dang"),
                ("塅", "di"),
                ("壅", "yong"),
                ("乙", "yi"),
                ("丙", "bing"),
                ("丁", "ding"),
                ("戊", "wu"),
                ("己", "ji"),
                ("庚", "geng"),
                ("辛", "xin"),
                ("壬", "ren"),
                ("癸", "gui"),
            ];
            let mut tsv = String::new();
            let mut made = 0usize;
            'outer: for a in POOL {
                for b in POOL {
                    for c in POOL {
                        if made >= 1_500 {
                            break 'outer;
                        }
                        tsv.push_str(&format!(
                            "{}{}{}\t{} {} {}\t1\n",
                            a.0, b.0, c.0, a.1, b.1, c.1
                        ));
                        made += 1;
                    }
                }
            }
            assert_eq!(made, 1_500);
            let tsv = CString::new(tsv).unwrap();
            assert_eq!(
                super::super::dict_admin::x1_engine_import_user_dict(ptr, tsv.as_ptr(), 1),
                -2,
                "超过用户词库上限：-2，整份拒绝"
            );
            super::super::x1_engine_free(ptr);
        }
    }
}
