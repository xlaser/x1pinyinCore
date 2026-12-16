//! 用户数据目录的只读解析（行为回放与调试工具共用）。
//!
//! 「当前生效的数据目录」由默认目录里的指针文件 `data_dir.txt` 决定：首行是自定义目录、
//! 合法且目录存在 → 用它；没有指针 / 指针非法 / 目录不可达 → 默认目录。
//! 默认目录：mac = `~/Library/Application Support/x1pinyin`，Windows = `%APPDATA%\x1pinyin`。
//!
//! 它和装的是开发版还是发布版无关（两者共用同一个数据目录）。容易混淆的三点：
//!
//! - **指针指向自定义目录时，默认目录里留下的是迁移前的旧库**。不读指针就会拿到陈旧数据。
//! - **环境变量缺失时不猜**：Windows 上 `%APPDATA%` 是从拉起方继承的，缺失时若各处
//!   回退成 `<当前目录>\x1pinyin`、系统临时目录等别的位置，引擎服务会悄悄跑在错误的库上。
//!   本模块定位不到默认目录就返回 `None`，由调用方报错或
//!   要求显式路径，**绝不换成别的目录**。
//! - **活库正在被输入法使用**：本模块只告诉你库在哪，不打开、不复制。要用就先复制
//!   （连同 `-wal` / `-shm`）到别处，再打开副本。
//!
//! 运行时的权威实现各在各处：Windows 引擎服务（带副作用：建默认目录、写回落标记；
//! `%APPDATA%` 缺失时另有系统目录兜底）、mac 输入法。本模块是只读、
//! 零副作用的同语义副本；服务 crate 依赖本 crate，反过来不行。指针校验规则改了要一起改。
//!
//! 消费方：`eval_replay`（行为回放的数据源定位）、调试工具的 mac 分支。

use std::path::{Path, PathBuf};

/// 指针文件名（放在默认目录里）。
pub const POINTER_FILE: &str = "data_dir.txt";

/// 数据目录是从哪来的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// 没有指针文件，或指针文件是空的。
    Default,
    /// 指针合法，目录当前存在。
    Pointer,
    /// 指针文件在，但首行不是合法的目录路径——用的是默认目录。
    PointerInvalid,
    /// 指针合法，但目录当前不可达（盘没挂载等）——用的是默认目录。
    PointerUnreachable,
}

impl Resolution {
    /// 这次实际用的是不是默认目录。
    pub fn is_default(&self) -> bool {
        !matches!(self, Resolution::Pointer)
    }

    /// 写进输出里的一句话说清来源。
    pub fn describe(&self) -> &'static str {
        match self {
            Resolution::Default => "默认数据目录（没有指针）",
            Resolution::Pointer => "自定义数据目录（指针指向）",
            Resolution::PointerInvalid => {
                "默认数据目录（指针文件在但内容非法，自定义目录没被采用）"
            }
            Resolution::PointerUnreachable => "默认数据目录（指针指向的自定义目录当前不可达）",
        }
    }
}

/// 默认数据目录。定位它所需的环境变量（mac `HOME` / Windows `APPDATA`）缺失或为空时
/// 返回 `None`——不猜成别的位置（见模块文档）。
pub fn default_data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
        Some(PathBuf::from(appdata).join("x1pinyin"))
    } else {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(PathBuf::from(home).join("Library/Application Support/x1pinyin"))
    }
}

/// 定位不到默认目录时的说明（给报错用）。
pub fn missing_env_name() -> &'static str {
    if cfg!(windows) {
        "APPDATA"
    } else {
        "HOME"
    }
}

/// 校验指针文件的首行（纯函数）：合法返回规范化后的路径，否则 `None`。
///
/// 规则 = Windows 服务与 mac 端校验规则的并集：
/// 非空、绝对路径、至少有一个普通分量（拒绝盘根和单独的 `/`）、不含 `..` 或 `.`、
/// 不在 Windows 系统目录之内（含其子目录）。
pub fn validate_pointer_line(content: &str) -> Option<PathBuf> {
    let first = content.lines().next().unwrap_or("");
    let trimmed = first.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    if !Path::new(trimmed).is_absolute() {
        return None;
    }
    // 按原始字符串逐段看：`.` 和 `..` 都拒绝（标准库的 components() 会把中间的 `.` 吃掉）
    let segments: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    let normals = segments
        .iter()
        .filter(|s| !(cfg!(windows) && s.len() == 2 && s.ends_with(':')))
        .count();
    if normals == 0 || segments.iter().any(|s| *s == ".." || *s == ".") {
        return None;
    }
    // Windows 系统目录黑名单（小写比较）。在 mac 上路径以 `/` 分隔，这些形态不会命中。
    if inside_windows_system_dir(&trimmed.to_ascii_lowercase()) {
        return None;
    }
    if cfg!(windows) {
        Some(PathBuf::from(trimmed.replace('/', "\\")))
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// 小写路径是否落在 Windows 系统目录**之内**：等于系统目录，或位于其下。
/// 先剥掉盘符 / `\\?\` 前缀，任意盘符同样生效；UNC 等没有这些前缀的原样比较。
///
/// 不能只比「结尾」：`C:\Program Files\x` 这类子路径的结尾不是目录名本身，
/// 只比结尾会放行（这些输入在 mac 上因「不是绝对路径」被拒，缺口不易暴露）。
/// 与 Windows 服务的校验规则同款，改一处必改另一处。
fn inside_windows_system_dir(lower: &str) -> bool {
    let rest = lower.strip_prefix("\\\\?\\").unwrap_or(lower);
    let body = match rest.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &rest[2..],
        _ => rest,
    };
    [
        "\\windows",
        "\\program files",
        "\\program files (x86)",
        "\\programdata",
    ]
    .iter()
    .any(|bad| body == *bad || body.starts_with(&format!("{bad}\\")))
}

/// 解析（纯函数，可单测）：`default_dir` 是默认目录，`pointer_content` 是指针文件的内容
/// （读不到指针文件时传 `None`）。
pub fn resolve_with(default_dir: &Path, pointer_content: Option<&str>) -> (PathBuf, Resolution) {
    let Some(content) = pointer_content else {
        return (default_dir.to_path_buf(), Resolution::Default);
    };
    if content.trim().is_empty() {
        return (default_dir.to_path_buf(), Resolution::Default);
    }
    match validate_pointer_line(content) {
        None => (default_dir.to_path_buf(), Resolution::PointerInvalid),
        Some(dir) => {
            if dir.is_dir() {
                (dir, Resolution::Pointer)
            } else {
                (default_dir.to_path_buf(), Resolution::PointerUnreachable)
            }
        }
    }
}

/// 读真实环境解析当前生效的数据目录。`Err` = 定位不到默认目录（环境变量缺失），
/// 内容是缺的变量名——调用方应报错或要求显式路径，不要换成别的目录。
pub fn resolve() -> Result<(PathBuf, Resolution), String> {
    let default = default_data_dir().ok_or_else(|| missing_env_name().to_string())?;
    let pointer = std::fs::read_to_string(default.join(POINTER_FILE)).ok();
    Ok(resolve_with(&default, pointer.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Option<String> {
        validate_pointer_line(s).map(|p| p.to_string_lossy().into_owned())
    }

    #[test]
    fn pointer_line_accepts_plain_absolute_dir() {
        if cfg!(windows) {
            assert_eq!(v("D:\\x1pyData"), Some("D:\\x1pyData".into()));
            assert_eq!(v("  D:/x1pyData/  "), Some("D:\\x1pyData".into()));
        } else {
            assert_eq!(
                v("/Volumes/Develop/x1pyData"),
                Some("/Volumes/Develop/x1pyData".into())
            );
            assert_eq!(
                v("  /Volumes/Develop/x1pyData/  "),
                Some("/Volumes/Develop/x1pyData".into())
            );
        }
    }

    #[test]
    fn pointer_line_rejects_empty_relative_root_and_traversal() {
        assert_eq!(v(""), None);
        assert_eq!(v("   "), None);
        assert_eq!(v("x1pyData"), None, "相对路径");
        assert_eq!(v("./x1pyData"), None, "相对路径");
        if cfg!(windows) {
            assert_eq!(v("C:\\"), None, "盘根");
            assert_eq!(v("D:\\a\\..\\b"), None, "穿越");
            assert_eq!(v("D:\\a\\.\\b"), None, "穿越");
        } else {
            assert_eq!(v("/"), None, "根目录");
            assert_eq!(v("/a/../b"), None, "穿越");
        }
    }

    #[test]
    fn pointer_line_rejects_windows_system_dirs() {
        // 这几条在 mac 上也因为「不是绝对路径」被拒；在 Windows 上是因为黑名单
        assert_eq!(v("C:\\Windows"), None);
        assert_eq!(v("C:\\Windows\\System32\\x"), None);
        assert_eq!(v("C:\\Program Files\\x"), None);
        assert_eq!(v("C:\\ProgramData"), None);
        if cfg!(windows) {
            assert_eq!(
                v("C:\\Users\\me\\x1pyData"),
                Some("C:\\Users\\me\\x1pyData".into())
            );
            // 系统目录的子路径、其它盘符、`\\?\` 前缀同样拒绝
            //（只比结尾时 `C:\Program Files\x` 会被放行）
            assert_eq!(v("C:\\ProgramData\\x1pinyin"), None);
            assert_eq!(v("C:\\Program Files (x86)\\x"), None);
            assert_eq!(v("D:\\Windows\\System32"), None);
            assert_eq!(v("\\\\?\\C:\\Program Files\\x"), None);
            // 名字只是以系统目录开头、但不是它的目录，不在黑名单内
            assert_eq!(v("C:\\ProgramFilesx"), Some("C:\\ProgramFilesx".into()));
        }
    }

    #[test]
    fn resolve_with_covers_four_outcomes() {
        let tmp = crate::test_tmp::dir().join(format!(
            "x1_datadir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let default = tmp.join("default");
        let custom = tmp.join("custom");
        std::fs::create_dir_all(&default).unwrap();
        std::fs::create_dir_all(&custom).unwrap();
        let custom_s = custom.to_string_lossy().into_owned();

        let (dir, how) = resolve_with(&default, None);
        assert_eq!((dir, how), (default.clone(), Resolution::Default));
        let (dir, how) = resolve_with(&default, Some("\n\n"));
        assert_eq!((dir, how), (default.clone(), Resolution::Default));
        let (dir, how) = resolve_with(&default, Some(&format!("{custom_s}\n")));
        assert_eq!((dir, how), (custom.clone(), Resolution::Pointer));
        let (dir, how) = resolve_with(&default, Some("relative/path"));
        assert_eq!((dir, how), (default.clone(), Resolution::PointerInvalid));
        let (dir, how) = resolve_with(&default, Some(&format!("{custom_s}/missing")));
        assert_eq!(
            (dir, how),
            (default.clone(), Resolution::PointerUnreachable)
        );
        assert!(Resolution::PointerInvalid.is_default() && !Resolution::Pointer.is_default());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_on_this_machine_is_absolute() {
        // 回放 / 调试工具在本机必须能定位到绝对路径的数据目录（冒烟守护；CI 或被裁剪过
        // 环境的进程里定位不到时是 Err，那种情况调用方要显式给路径）
        if let Ok((dir, how)) = resolve() {
            assert!(dir.is_absolute(), "数据目录应是绝对路径: {dir:?}");
            eprintln!("[data_dir] {dir:?} ← {}", how.describe());
        }
    }
}
