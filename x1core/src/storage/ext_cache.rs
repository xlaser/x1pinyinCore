//! 扩展词库合并基底。
//!
//! 「打开着的分类 + 系统词库」算成一份编译缓存。三段内容（arena / 词索引 / 单字表）
//! 与系统词库编译缓存同一格式、同一套校验，只有文件头不同：
//!
//! ```text
//! off 0   magic "X1DEX001" (8B)
//! off 8   key    32B ASCII（合并键，SHA-256 十六进制前 32 位）
//! off 40  entries u32 LE（合并后词条数，诊断用，不参与校验）
//! off 44  arena_len / wi_len / sc_len (u32×3)
//! off 56  [arena][wi][single_chars]
//! ```
//!
//! **文件名带键**：`dict.ext_arena_cache.<键前 8 位>.bin`，每次重算写一个新文件，
//! 不覆盖旧文件。Windows 上文件被映射期间能否被替换没有实测保证（`dict_cache.rs`
//! 与 `mmap_file.rs` 的注释说法相反），带键的文件名直接绕开这个问题。

// 过渡期豁免（扩展词库接线期间）：本模块是 crate 私有的，在后续任务把
// 装载接进引擎的选基底、把合并键与写入接进重算子命令之前，非测试构建里这些函数只有
// 测试在调（测试构建不豁免，照常查死代码）。生产调用方接上之后删除本行，否则以后
// 本模块真正的死代码不再报警。
#![cfg_attr(not(test), allow(dead_code))]

use std::path::{Path, PathBuf};

use crate::dict::{Dict, WordIndexSpans};
use crate::mmap_file::MmapRegion;
use crate::storage::ext_dict::{ext_db_path, ExtDictStore};
use crate::storage::Storage;
use crate::trie_arena::TrieArena;

pub const EXT_MAGIC: &[u8; 8] = b"X1DEX001";
pub const EXT_HEADER_LEN: usize = 56;
const KEY_LEN: usize = 32;
const FILE_PREFIX: &str = "dict.ext_arena_cache.";

/// 合并键：系统词库的三个键 + 打开着的分类的 `(id, version)`，任一变化键就变。
///
/// 哈希原文 = `extdict-v1|<sync_hash>|<rev>|<rows>`，后接 `sig` 里每个分类一段
/// `|<id>:<version>`。顺序敏感：调用方保证 `sig` 按 id 升序。
pub fn merged_key(sync_hash: &str, rev: u64, rows: u32, sig: &[(i64, i64)]) -> String {
    let mut s = format!("extdict-v1|{sync_hash}|{rev}|{rows}");
    for (id, version) in sig {
        s.push_str(&format!("|{id}:{version}"));
    }
    crate::sha256::sha256_hex(s.as_bytes())[..KEY_LEN].to_string()
}

/// 合并文件的路径：数据目录下、带键的文件名。
///
/// `key` 必须是 [`merged_key`] 的产出（至少 8 个 ASCII 字节）；更短的键切片会 panic。
pub fn merged_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{FILE_PREFIX}{}.bin", &key[..8]))
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// 文件头校验：魔数、键、三段长度自洽、总长精确。任一不符 → None。
pub fn parse_header(bytes: &[u8], key: &str) -> Option<(u32, usize, usize, usize)> {
    if bytes.len() < EXT_HEADER_LEN || &bytes[..8] != EXT_MAGIC.as_slice() {
        return None;
    }
    if &bytes[8..8 + KEY_LEN] != key.as_bytes() {
        return None;
    }
    let entries = u32_at(bytes, 40);
    let (a, w, s) = (
        u32_at(bytes, 44) as usize,
        u32_at(bytes, 48) as usize,
        u32_at(bytes, 52) as usize,
    );
    if EXT_HEADER_LEN + a + w + s != bytes.len() {
        return None; // 精确长度：尾随垃圾、截断都拒绝
    }
    Some((entries, a, w, s))
}

/// 装载。`X1_DICT_CACHE=0`、文件缺失、键不符、arena 或词索引校验失败 → None。
/// 单字表 `sc` 在这里原样返回，其解码校验由调用方 `Dict::from_cached` 负责。
pub(crate) fn load_merged(dir: &Path, key: &str) -> Option<(TrieArena, WordIndexSpans, Vec<u8>)> {
    if crate::storage::dict_cache::cache_disabled() {
        return None;
    }
    let path = merged_path(dir, key);
    // ① mmap 零拷贝（同 dict_cache::load）
    if let Some(region) = MmapRegion::open(&path) {
        let bytes = region.bytes();
        if let Some((_, a, w, _)) = parse_header(bytes, key) {
            let arena = TrieArena::from_mapped_range(region.clone(), EXT_HEADER_LEN, a);
            let wi = WordIndexSpans::from_mapped_range(region.clone(), EXT_HEADER_LEN + a, w);
            if let (Some(arena), Some(wi)) = (arena, wi) {
                let sc = bytes[EXT_HEADER_LEN + a + w..].to_vec();
                return Some((arena, wi, sc));
            }
        }
    }
    // ② 自有读回退
    let bytes = std::fs::read(&path).ok()?;
    let (_, a, w, _) = parse_header(&bytes, key)?;
    let arena = TrieArena::from_bytes(bytes[EXT_HEADER_LEN..EXT_HEADER_LEN + a].to_vec())?;
    let wi =
        WordIndexSpans::from_bytes(bytes[EXT_HEADER_LEN + a..EXT_HEADER_LEN + a + w].to_vec())?;
    let sc = bytes[EXT_HEADER_LEN + a + w..].to_vec();
    Some((arena, wi, sc))
}

/// 写入：先写 `.tmp` 再改名，读者永远只见完整文件。失败返回 None（调用方决定怎么报）。
///
/// 不受 `X1_DICT_CACHE` 门控：那个旋钮只管读（`load_merged`）。
pub(crate) fn save_merged(dir: &Path, key: &str, entries: u32, dict: &Dict) -> Option<PathBuf> {
    if key.len() != KEY_LEN {
        return None;
    }
    let (arena_b, wi_b, sc) = dict.cached_blobs()?;
    let path = merged_path(dir, key);
    let tmp = path.with_extension("bin.tmp");
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        let mut head = [0u8; EXT_HEADER_LEN];
        head[..8].copy_from_slice(EXT_MAGIC);
        head[8..8 + KEY_LEN].copy_from_slice(key.as_bytes());
        head[40..44].copy_from_slice(&entries.to_le_bytes());
        head[44..48].copy_from_slice(&(arena_b.len() as u32).to_le_bytes());
        head[48..52].copy_from_slice(&(wi_b.len() as u32).to_le_bytes());
        head[52..56].copy_from_slice(&(sc.len() as u32).to_le_bytes());
        f.write_all(&head)?;
        f.write_all(arena_b)?;
        f.write_all(wi_b)?;
        f.write_all(&sc)?;
        f.sync_all()
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    // Windows 的 rename 不覆盖已存在目标：先删后改名（同 dict_cache::save）。
    // 目标文件名带键，同键重算才会撞上，删掉的也只是上一份同内容的文件。
    let _ = std::fs::remove_file(&path);
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(path)
}

/// 删除不是当前键的合并文件，返回删掉的个数。删不掉的静默跳过（可能还被别的
/// 进程映射着，下次再清）。
///
/// 只认「`dict.ext_arena_cache.` 前缀 + `.bin` 后缀」这个名字形状（不校验中间是否为
/// 8 位十六进制键——这些文件都是本模块写的，宽泛清理即可）。系统词库缓存
/// `dict.arena_cache.bin`、没写完的 `.bin.tmp` 都不匹配，不动。
/// `keep_key` 不足 8 个字节 = 没有要保留的文件。
pub fn cleanup_stale(dir: &Path, keep_key: &str) -> usize {
    let keep_tag = keep_key.get(..8);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(tag) = name
            .strip_prefix(FILE_PREFIX)
            .and_then(|r| r.strip_suffix(".bin"))
        else {
            continue;
        };
        if Some(tag) == keep_tag {
            continue;
        }
        if std::fs::remove_file(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[derive(Debug)]
pub enum RebuildError {
    Sqlite(rusqlite::Error),
    /// 写合并文件失败（磁盘满、目录不可写等）。
    WriteFailed(PathBuf),
}

impl From<rusqlite::Error> for RebuildError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl std::fmt::Display for RebuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "数据库错误: {e}"),
            Self::WriteFailed(p) => write!(f, "写合并文件失败: {}", p.display()),
        }
    }
}

/// 一次重算的结果。
#[derive(Debug, Clone)]
pub struct RebuildReport {
    pub key: String,
    pub path: PathBuf,
    /// 合并基底里的词条数（系统词 + 生效的扩展词）。
    pub entries: u32,
    /// 因为系统词库或先导入的分类里已有而被跳过的扩展词条数。
    pub skipped: u32,
}

/// 逃生口 `X1_EXT_DICT=0`：整体当作没有扩展词库。
pub(crate) fn ext_disabled() -> bool {
    std::env::var("X1_EXT_DICT")
        .map(|v| v == "0")
        .unwrap_or(false)
}

/// 引擎启动、切换基底时的期望合并键。`None` = 走原路径（没有扩展词库、没有打开着的
/// 分类、合并布局、系统词库没有缓存键、逃生口关闭、扩展词库文件读不出来）。
pub(crate) fn expected_key(storage: &Storage) -> Option<String> {
    if ext_disabled() || !storage.is_split() {
        return None;
    }
    let (hash, rev, rows) = crate::storage::dict_cache::keys(storage)?;
    let ext = ExtDictStore::open_existing(&ext_db_path(storage.dict_path()?)).ok()??;
    let sig = ext.enabled_signature().ok()?;
    if sig.is_empty() {
        return None;
    }
    Some(merged_key(&hash, rev, rows, &sig))
}

/// 重算：系统词库 + 打开着的分类 → 一份合并基底文件。
///
/// 给独立子进程调用，**不打开引擎、不碰 user.db**。两个库都只读。
/// 返回 `Ok(None)` = 没有可合并的，什么也不写。
pub fn rebuild(dict_db: &Path, ext_db: &Path) -> Result<Option<RebuildReport>, RebuildError> {
    let storage = Storage::open_readonly(dict_db)?;
    let Some((hash, rev, rows)) = crate::storage::dict_cache::keys(&storage) else {
        return Ok(None);
    };
    if !ext_db.exists() {
        return Ok(None);
    }
    let ext = ExtDictStore::open_readonly(ext_db)?;
    let sig = ext.enabled_signature()?;
    if sig.is_empty() {
        return Ok(None);
    }
    let key = merged_key(&hash, rev, rows, &sig);

    let mut dict = Dict::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut entries: u32 = 0;
    // ① 系统词：同一条 SQL、同一个顺序（ORDER BY freq DESC）——系统词这部分的
    //    平频先后必须与不装扩展词库时一致。
    storage.for_each_trie_word(|pinyin, text, freq, is_primary| {
        dict.insert(pinyin, text, freq, is_primary);
        seen.insert((text.to_string(), pinyin.to_string()));
        entries += 1;
        Ok(())
    })?;
    // ② 扩展词：排在全部系统词之后；按分类 id 升序（先导入的优先）
    let mut skipped: u32 = 0;
    for (category_id, _) in &sig {
        for (text, pinyin, _src_freq) in ext.all_words(*category_id)? {
            // 只补缺失。不能用 Dict::insert 的默认合并——它对同 (词, 读音) 取较高
            // 频率，会把系统词库里手工调优的词频抬高。
            if !seen.insert((text.clone(), pinyin.clone())) {
                skipped += 1;
                continue;
            }
            // _src_freq 不读：合并基底里的频率一律按字频估
            let freq = crate::char_freq::compute_freq(&text).max(1);
            let is_primary = text
                .chars()
                .zip(pinyin.split_whitespace())
                .next()
                .map(|(c, syl)| crate::char_freq::is_primary_reading(c, syl))
                .unwrap_or(true);
            dict.insert(&pinyin, &text, freq, is_primary);
            entries += 1;
        }
    }
    dict.shrink_to_fit();
    dict.finish_load();

    let dir = dict_db.parent().unwrap_or(Path::new("."));
    let path = save_merged(dir, &key, entries, &dict)
        .ok_or(RebuildError::WriteFailed(merged_path(dir, &key)))?;
    // 旧键的文件：能删就删，删不掉（仍被别的进程映射着）下次再清。
    cleanup_stale(dir, &key);
    Ok(Some(RebuildReport {
        key,
        path,
        entries,
        skipped,
    }))
}
