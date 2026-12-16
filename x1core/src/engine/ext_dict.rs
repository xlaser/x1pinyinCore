//! 扩展词库在引擎这一层的行为。
//!
//! 本文件包含基底的状态与切换、分类与词条管理、导入导出、用户词库满了之后的自动挪出，
//! 以及已有大词库的一键转存。

use super::dict_admin::{is_standard_import_header, split_import_line};
use super::Engine;
use crate::storage::ext_dict::{
    ext_db_path, ext_error, ExtCategory, ExtDictStore, ExtWord, AUTO_KIND_MIGRATED,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// 扩展词库此刻的状态。运行信息与排障用（`X1_EXT_DICT=0`、合并布局下恒为 `Off`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtDictState {
    /// 没有打开着的分类（或没有扩展词库）。
    Off,
    /// 打字用的基底是合并基底，扩展词生效。
    Active,
    /// 有打开着的分类，但合并文件还没就位（没重算、过期、损坏）；扩展词暂时不生效。
    Pending,
}

impl Engine {
    pub fn ext_dict_state(&self) -> ExtDictState {
        if self.ext_loaded_key.is_some() && self.ext_loaded_key == self.ext_want_key {
            ExtDictState::Active
        } else if self.ext_want_key.is_some() {
            ExtDictState::Pending
        } else {
            ExtDictState::Off
        }
    }

    /// 基底不是最新的，需要后台重算并切换。两个键相等就不需要——所以改名、删掉一个
    /// 空分类这类不改变合并键的操作不会误触发。
    pub fn ext_rebuild_pending(&self) -> bool {
        self.ext_loaded_key != self.ext_want_key
    }

    /// 重新选基底（重算完成后调用）：装载新的合并文件、把用户词重新叠上去、清段查询
    /// 缓存。返回现在是否在合并基底上。
    ///
    /// 与 `reload_user_state` 的区别：**不清 pending 学习增量**——后者是「以库为准全量
    /// 重载」，会丢最多 60 秒没落盘的学习，只适合管理器直改了库之后用。
    pub fn reload_x1dict_base(&mut self) -> bool {
        self.rebuild_dict();
        self.ext_loaded_key.is_some()
    }

    /// 期望的合并文件是否已就位（Windows 服务在请求间隙轮询用）：
    /// 只做一次 `stat`，微秒级。重算子进程跑完后文件出现，调用方再调用
    /// [`Self::reload_x1dict_base`] 切换——**不能**每次 pending 就直接 reload，
    /// 那会重走基底构建（300–400ms，落在请求延迟里）。
    pub fn ext_merged_ready(&self) -> bool {
        let Some(key) = self.ext_want_key.as_deref() else {
            return false;
        };
        let Some(dir) = self
            .storage
            .as_ref()
            .filter(|s| s.is_split())
            .and_then(|s| s.dict_path())
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        else {
            return false;
        };
        crate::storage::ext_cache::merged_path(&dir, key).is_file()
    }
}

impl Engine {
    /// 打开扩展词库（文件不存在就建）。内存模式、合并布局 → 报错：扩展词库只在
    /// 分离布局下生效（合并布局是回退和测试路径）。
    fn ext_store(&self) -> rusqlite::Result<ExtDictStore> {
        let storage = self
            .storage
            .as_ref()
            .filter(|s| s.is_split())
            .ok_or_else(|| ext_error("扩展词库只在分离布局下可用"))?;
        let dir = storage
            .dict_path()
            .and_then(|p| p.parent())
            .ok_or_else(|| ext_error("找不到数据目录"))?;
        ExtDictStore::open(&ext_db_path(&dir.join("dict.db")))
    }

    /// 只读打开扩展词库：文件不存在返回 None（**不建库**）。列表 / 查询 / 导出用——
    /// 打开「扩展词库」页或探针 `engine_info` 不能有「顺手建一个空库」的副作用
    /// （首次建库只在新建分类时发生）。
    fn ext_store_ro(&self) -> rusqlite::Result<Option<ExtDictStore>> {
        let storage = self
            .storage
            .as_ref()
            .filter(|s| s.is_split())
            .ok_or_else(|| ext_error("扩展词库只在分离布局下可用"))?;
        let dir = storage
            .dict_path()
            .and_then(|p| p.parent())
            .ok_or_else(|| ext_error("找不到数据目录"))?;
        ExtDictStore::open_existing(&ext_db_path(&dir.join("dict.db")))
    }

    /// 扩展词库有改动之后调用：重新算「现在应该是哪个键」。与当前装着的键不一致时
    /// `ext_rebuild_pending()` 为真，由常驻进程拉起重算。Windows 设置程序直连写库后，
    /// 服务收到通知也调它。
    pub fn ext_mark_dirty(&mut self) {
        self.ext_want_key = self
            .storage
            .as_ref()
            .and_then(crate::storage::ext_cache::expected_key);
    }

    /// 按创建顺序列出全部分类；内存模式或合并布局返回错误。没有扩展词库时为空列表
    /// （不建库）。
    pub fn ext_categories(&self) -> rusqlite::Result<Vec<ExtCategory>> {
        match self.ext_store_ro()? {
            Some(s) => s.categories(),
            None => Ok(Vec::new()),
        }
    }

    /// 新建分类并返回其 id。空名字报错；成功后重算目标键（空分类不会改变目标键）。
    pub fn ext_category_create(&mut self, name: &str) -> rusqlite::Result<i64> {
        let id = self.ext_store()?.create_category(name, None)?;
        self.ext_mark_dirty();
        Ok(id)
    }

    /// 改名不改变合并键，不触发重算。空名字或分类不存在时报错。
    pub fn ext_category_rename(&mut self, id: i64, name: &str) -> rusqlite::Result<()> {
        self.ext_store()?.rename_category(id, name)
    }

    /// 打开或关闭分类，成功后重算目标键；分类不存在时报错。
    pub fn ext_category_set_enabled(&mut self, id: i64, enabled: bool) -> rusqlite::Result<()> {
        self.ext_store()?.set_category_enabled(id, enabled)?;
        self.ext_mark_dirty();
        Ok(())
    }

    /// 删除分类，连带删它的全部词，成功后重算目标键；分类不存在时报错。
    pub fn ext_category_delete(&mut self, id: i64) -> rusqlite::Result<()> {
        self.ext_store()?.delete_category(id)?;
        self.ext_mark_dirty();
        Ok(())
    }

    /// 清空分类里的词，分类保留，成功后重算目标键；分类不存在时报错。
    pub fn ext_category_clear(&mut self, id: i64) -> rusqlite::Result<()> {
        self.ext_store()?.clear_category(id)?;
        self.ext_mark_dirty();
        Ok(())
    }

    /// 按导入顺序取分类里的一页词条；`filter` 同时匹配词和去空格的读音。
    pub fn ext_words_page(
        &self,
        category_id: i64,
        filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> rusqlite::Result<Vec<ExtWord>> {
        match self.ext_store_ro()? {
            Some(s) => s.words_page(category_id, filter, limit, offset),
            None => Ok(Vec::new()),
        }
    }

    /// 返回分类里符合 `filter` 的词条数；过滤口径与 [`Self::ext_words_page`] 一致。
    pub fn ext_words_count(&self, category_id: i64, filter: Option<&str>) -> rusqlite::Result<i64> {
        match self.ext_store_ro()? {
            Some(s) => s.word_count_filtered(category_id, filter),
            None => Ok(0),
        }
    }

    /// 从分类里删词。返回删掉的条数；有实际删除时重算目标键。
    ///
    /// 刻意**不**在内存里立刻屏蔽这个词：现有的按文本墓碑（`Dict::remove_by_text`）
    /// 会连带屏蔽系统词库里同文本的词，而用户只是想从自己的分类里删掉这一条。
    /// 等重算、切换基底后生效（一两秒内）。这里也不写学习层黑名单。
    pub fn ext_words_delete(
        &mut self,
        category_id: i64,
        keys: &[(String, String)],
    ) -> rusqlite::Result<usize> {
        let n = self.ext_store()?.delete_words(category_id, keys)?;
        if n > 0 {
            self.ext_mark_dirty();
        }
        Ok(n)
    }
}

/// 导入之前先算给用户看的几个数（确认框用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtImportPreview {
    /// 通过读音守卫、可以导入的行数。
    pub accepted: usize,
    /// 字数和音节数对不上、或补不出完整读音而跳过的行数。
    pub skipped: usize,
    /// 其中系统词库里已有的条数。照样存进分类，但打字时不生效、不改变现有排序。
    pub dup_system: usize,
    /// 其中这个分类里已经有的条数（不含文件内部重复）。重复导入不新增。
    pub already_present: usize,
    /// 其中文件内部重复的条数：同一个 (词, 读音) 出现多次，只有第一次会真正入库
    /// （`insert_words` 是 INSERT OR IGNORE）。不计入 `to_insert()`，否则确认框上的
    /// 「将导入 N 条」会比实际多。
    pub dup_in_file: usize,
}

impl ExtImportPreview {
    /// 真正会新增的条数。
    pub fn to_insert(&self) -> usize {
        self.accepted - self.already_present - self.dup_in_file
    }
}

/// 一次导入的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtImportReport {
    pub category_id: i64,
    /// 真正新增的条数（分类里已有的不算）。
    pub imported: usize,
    pub skipped: usize,
}

/// 导入/预览的进度事件（Windows 后台导入的进度条；mac 可同源使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtImportStage {
    /// 解析文件：`done_bytes` / `total_bytes` 为已读与总字节数（按 64KB 节流回调）。
    Parsing {
        done_bytes: usize,
        total_bytes: usize,
    },
    /// 写入数据库：`done` = 已处理行数（按批推进），`total` = 通过守卫待写入的总行数。
    Writing { done: usize, total: usize },
}

/// `insert_words` 单批最多写多少行：整批一个事务，几十万行一次写完会把写锁握太久。
/// 分批后每批提交一次；中途出错时已写入的批次保留（重复导入幂等，重跑会跳过它们）。
/// 5000 行一批——进度条按批推进，5000 行约 60ms 一批（百万条 ~200 次
/// 更新，约 15 帧/秒）；写锁窗口也更短，管理器翻页查询不被大事务挡住。
const IMPORT_BATCH_ROWS: usize = 5_000;

impl Engine {
    /// 解析导入文本：与用户词库导入同一套守卫（字数 = 音节数、读音补成完整全拼）。
    /// 频率原文转不成整数就当没有。返回 (可导入的行, 跳过的行数)。
    ///
    /// 同一条路吃两种格式（支持 Rime YAML）：
    /// - 纯 TSV：`词\t读音\t频率`，首行可以是表头。
    /// - Rime 词典 YAML（`*.dict.yaml`）：`---`/`...` 包着的 YAML 头整段跳过，`#` 注释行
    ///   跳过，正文同样是 `词\t读音\t权重`。只有词没有读音的行（Rime 靠基础词典自动编码）
    ///   无法确定读音，按少于两列跳过。
    ///
    /// 解析过程中按字节回报进度（约每 64KB 一次，结尾保证报一次 total/total）。
    fn parse_ext_tsv_progress(
        &self,
        tsv: &str,
        on_bytes: &mut dyn FnMut(usize, usize),
    ) -> (Vec<(String, String, Option<i64>)>, usize) {
        let total_bytes = tsv.len();
        let mut done_bytes = 0usize;
        let mut last_report = 0usize;
        let mut out = Vec::new();
        let mut skipped = 0usize;
        let mut first = true;
        let mut in_yaml_header = false;
        for raw in tsv.split('\n') {
            done_bytes = (done_bytes + raw.len() + 1).min(total_bytes);
            if done_bytes.saturating_sub(last_report) >= 64 * 1024 {
                last_report = done_bytes;
                on_bytes(done_bytes, total_bytes);
            }
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            // Rime YAML 头部块：从 `---` 到 `...` 整段跳过（name/version/sort 等不是词条）。
            if line == "---" {
                in_yaml_header = true;
                continue;
            }
            if in_yaml_header {
                if line == "..." {
                    in_yaml_header = false;
                }
                continue;
            }
            // 注释行（Rime 用 # 开头，含 #####/### 分段标记）。
            if line.starts_with('#') {
                continue;
            }
            if first {
                first = false;
                if is_standard_import_header(line) {
                    continue;
                }
            }
            let Some((text, pinyin, freq_raw)) = split_import_line(line) else {
                continue;
            };
            if !super::user_word_pinyin_matches(text, pinyin) {
                skipped += 1;
                continue;
            }
            let pinyin = self.full_reading(text, pinyin);
            if !self.has_full_reading(text, &pinyin) {
                skipped += 1;
                continue;
            }
            out.push((
                text.to_string(),
                pinyin,
                freq_raw.and_then(|s| s.parse::<i64>().ok()),
            ));
        }
        on_bytes(total_bytes, total_bytes);
        (out, skipped)
    }

    /// 导入前预览。`category_id` 给了（且大于 0）才算「分类里已有多少」。
    pub fn ext_import_preview(
        &self,
        tsv: &str,
        category_id: Option<i64>,
    ) -> rusqlite::Result<ExtImportPreview> {
        self.ext_import_preview_with_progress(tsv, category_id, &mut |_| {})
    }

    /// 同 [`Self::ext_import_preview`]，解析阶段回报 `ExtImportStage::Parsing` 进度
    /// （后台预览用：解析百万行约 1–2 秒，不能悄无声息）。
    pub fn ext_import_preview_with_progress(
        &self,
        tsv: &str,
        category_id: Option<i64>,
        on_progress: &mut dyn FnMut(ExtImportStage),
    ) -> rusqlite::Result<ExtImportPreview> {
        let (words, skipped) = {
            let mut cb = |done: usize, total: usize| {
                on_progress(ExtImportStage::Parsing {
                    done_bytes: done,
                    total_bytes: total,
                });
            };
            self.parse_ext_tsv_progress(tsv, &mut cb)
        };
        // 系统词库的 (词, 读音) 集合：只在导入时建一次，几十毫秒
        let mut system: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        if let Some(storage) = &self.storage {
            storage.for_each_trie_word(|pinyin, text, _, _| {
                system.insert((text.to_string(), pinyin.to_string()));
                Ok(())
            })?;
        }
        let store = self.ext_store()?;
        let present: std::collections::HashSet<(String, String)> = match category_id {
            Some(id) if id > 0 => store
                .all_words(id)?
                .into_iter()
                .map(|(text, pinyin, _)| (text, pinyin))
                .collect(),
            _ => std::collections::HashSet::new(),
        };
        let (mut dup_system, mut already_present, mut dup_in_file) = (0usize, 0usize, 0usize);
        // 文件内已见的 (词, 读音)：重复出现的键从第二次起算 dup_in_file，不算新增
        let mut seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        for (text, pinyin, _) in &words {
            let key = (text.clone(), pinyin.clone());
            if system.contains(&key) {
                dup_system += 1;
            }
            if !seen.insert(key.clone()) {
                dup_in_file += 1;
            } else if present.contains(&key) {
                already_present += 1;
            }
        }
        Ok(ExtImportPreview {
            accepted: words.len(),
            skipped,
            dup_system,
            already_present,
            dup_in_file,
        })
    }

    /// 导入到一个分类。分类不存在报错（不悄悄新建）。导入后需要重算。
    pub fn ext_import(
        &mut self,
        category_id: i64,
        tsv: &str,
        source_name: Option<&str>,
    ) -> rusqlite::Result<ExtImportReport> {
        self.ext_import_with_batch_rows(category_id, tsv, source_name, IMPORT_BATCH_ROWS)
    }

    /// 同 [`Self::ext_import`]，解析与写库全程回报进度（Windows 后台
    /// 导入的进度条；mac 可同源使用）。回调在调用线程同步触发。
    pub fn ext_import_with_progress(
        &mut self,
        category_id: i64,
        tsv: &str,
        source_name: Option<&str>,
        on_progress: &mut dyn FnMut(ExtImportStage),
    ) -> rusqlite::Result<ExtImportReport> {
        self.ext_import_impl(
            category_id,
            tsv,
            source_name,
            IMPORT_BATCH_ROWS,
            on_progress,
        )
    }

    /// `ext_import` 的实现体。批次大小独立成参数：测试用小批次 + 故障注入模拟「前几批
    /// 已提交、后续批次失败」的半途态（生产固定走 [`IMPORT_BATCH_ROWS`]）。
    pub(super) fn ext_import_with_batch_rows(
        &mut self,
        category_id: i64,
        tsv: &str,
        source_name: Option<&str>,
        batch_rows: usize,
    ) -> rusqlite::Result<ExtImportReport> {
        self.ext_import_impl(category_id, tsv, source_name, batch_rows, &mut |_| {})
    }

    fn ext_import_impl(
        &mut self,
        category_id: i64,
        tsv: &str,
        source_name: Option<&str>,
        batch_rows: usize,
        on_progress: &mut dyn FnMut(ExtImportStage),
    ) -> rusqlite::Result<ExtImportReport> {
        let (words, skipped) = {
            let mut cb = |done: usize, total: usize| {
                on_progress(ExtImportStage::Parsing {
                    done_bytes: done,
                    total_bytes: total,
                });
            };
            self.parse_ext_tsv_progress(tsv, &mut cb)
        };
        // 错误不直接 return：先落到 outcome，标脏之后再统一返回。已提交的批次已经 bump
        // 分类版本，只要写进去过词，无论后面成功还是失败都必须 ext_mark_dirty()——
        // 否则库里有了新词，引擎却还以为不用重算。
        let total_rows = words.len();
        on_progress(ExtImportStage::Writing {
            done: 0,
            total: total_rows,
        });
        let mut imported = 0usize;
        let mut processed = 0usize;
        let mut outcome: rusqlite::Result<()> = Ok(());
        {
            let mut store = self.ext_store()?;
            store
                .category(category_id)?
                .ok_or_else(|| ext_error(format!("分类 {category_id} 不存在")))?;
            // 分批写：单批一个事务，避免大导入长时间占写锁。中途失败时报清已写入条数，
            // 已提交的批次保留（幂等，重新导入同一文件会跳过已有词条）。
            for batch in words.chunks(batch_rows.max(1)) {
                match store.insert_words(category_id, batch) {
                    Ok(k) => imported += k,
                    Err(e) => {
                        outcome = Err(ext_error(format!(
                            "导入中断：已写入 {imported} 条（重跑同一文件可续传，已存在的会跳过）；原因：{e}"
                        )));
                        break;
                    }
                }
                processed += batch.len();
                // 按行回调（不是 imported：重复词也走过了，进度才连续）
                on_progress(ExtImportStage::Writing {
                    done: processed.min(total_rows),
                    total: total_rows,
                });
            }
            if outcome.is_ok() {
                if let Some(name) = source_name.filter(|_| imported > 0) {
                    // 这里失败同样走统一出口：词已入库，下面照样标脏
                    outcome = store.set_category_source_name(category_id, name);
                }
            }
        }
        if imported > 0 {
            self.ext_mark_dirty();
        }
        outcome?;
        Ok(ExtImportReport {
            category_id,
            imported,
            skipped,
        })
    }

    /// 导出一个分类：每行「词 + Tab + 读音 + Tab + 导入时的频率」，没有频率的那一列留空。
    pub fn ext_export_tsv(&self, category_id: i64) -> rusqlite::Result<String> {
        let Some(store) = self.ext_store_ro()? else {
            return Ok(String::new());
        };
        store
            .category(category_id)?
            .ok_or_else(|| ext_error(format!("分类 {category_id} 不存在")))?;
        let mut out = String::new();
        for (text, pinyin, src_freq) in store.all_words(category_id)? {
            match src_freq {
                Some(f) => out.push_str(&format!("{text}\t{pinyin}\t{f}\n")),
                None => out.push_str(&format!("{text}\t{pinyin}\t\n")),
            }
        }
        Ok(out)
    }
}

impl Engine {
    /// 用户词库当前的行数和上限。同词多读音各算一行，与管理器显示及导入检查同口径。
    pub fn user_words_limit_state(&self) -> (usize, usize) {
        (
            self.user_words.values().map(Vec::len).sum(),
            Self::USER_WORDS_MAX,
        )
    }
}

impl Engine {
    /// 用户词库满了：把最久没用的一批词挪进自动分类「从用户词库挪出的词」。
    /// **不删**：词进了扩展词库，选词计数也保留。返回挪出的词数（0 = 没有可挪的）。
    ///
    /// 在 flush 的最后调用（本轮新增都已落盘，按写入时间选「最旧的」不会选到刚学的词）。
    pub(crate) fn evict_oldest_user_words(&mut self) -> rusqlite::Result<usize> {
        let storage = self
            .storage
            .as_mut()
            .filter(|s| s.is_split())
            .ok_or_else(|| ext_error("扩展词库只在分离布局下可用"))?;
        let texts = storage.user_words_oldest_texts(Self::USER_WORDS_EVICT_BATCH)?;
        if texts.is_empty() {
            return Ok(0);
        }
        let rows = storage.user_words_rows_for_texts(&texts)?;
        let dir = storage
            .dict_path()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .ok_or_else(|| ext_error("找不到数据目录"))?;
        let words: Vec<(String, String, Option<i64>)> = rows
            .iter()
            .map(|(t, p, f)| (t.clone(), p.clone(), Some(*f)))
            .collect();
        {
            let mut store = ExtDictStore::open(&ext_db_path(&dir.join("dict.db")))?;
            let category = store.create_category(
                "从用户词库挪出的词",
                Some(crate::storage::ext_dict::AUTO_KIND_EVICTED),
            )?;
            store.insert_words(category, &words)?;
        }
        storage.delete_user_words_batch(&texts)?;
        // 内存同步。选词计数（freq.counts）不动：挪出的词仍按「选过的词」排序。
        for text in &texts {
            self.user_words.remove(text);
            self.pending_upserts.remove(text);
            self.dict.remove_by_text(text);
        }
        self.seg_cache_clear();
        self.ext_mark_dirty();
        Ok(texts.len())
    }
}

/// 一次一键转存的结果。
#[derive(Debug, Clone)]
pub struct MigrateReport {
    /// 转存的词条数（按 (词, 读音) 去重）。
    pub moved: usize,
    /// 用户词库备份文件的路径。
    pub backup_path: PathBuf,
}

/// 一键转存可能失败的方式。
#[derive(Debug)]
pub enum MigrateError {
    /// 合并布局或内存模式：扩展词库不可用。
    NotSplit,
    Sqlite(rusqlite::Error),
    /// 条数核对不过。**此时没有清空**，用户词库原样保留。
    Verify {
        expected: usize,
        got: usize,
    },
}

impl From<rusqlite::Error> for MigrateError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl std::fmt::Display for MigrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSplit => write!(f, "当前不是分离布局，扩展词库不可用"),
            Self::Sqlite(e) => write!(f, "数据库错误: {e}"),
            Self::Verify { expected, got } => {
                write!(
                    f,
                    "转存后核对不一致（应 {expected} 条，实际 {got} 条），用户词库未清空"
                )
            }
        }
    }
}

/// 自 1970-01-01 起的天数 → (年, 月, 日)。民用历算法（Howard Hinnant 的 civil_from_days），
/// 不引入日期库。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 现在的 UTC 日期 `YYYY-MM-DD`。只用在分类名上；平台层有本地日期时自己传入。
fn utc_date_today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// 备份文件名用的时间戳 `YYYYMMDD-HHMMSS`（UTC）。
fn utc_timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let tod = secs.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        tod / 3600,
        tod % 3600 / 60,
        tod % 60
    )
}

impl Engine {
    /// 一键转存：备份用户词库 → 整体转存成自动分类「从用户词库转存 <日期>」
    /// → 条数核对通过才清空用户词库。
    ///
    /// 只动 `user_words` 和它在 `user_counts` 里的计数行；其余学习表不碰。
    /// `date_label`：分类名里的日期（平台层传本地日期）；`None` 用 UTC 日期。
    pub fn migrate_user_words_to_ext(
        &mut self,
        date_label: Option<&str>,
    ) -> Result<MigrateReport, MigrateError> {
        if !self.storage.as_ref().is_some_and(|s| s.is_split()) {
            return Err(MigrateError::NotSplit);
        }
        // 0. 先把内存里还没落盘的学习落盘，备份才是完整的
        self.flush().map_err(MigrateError::Sqlite)?;

        let (moved, backup_path, texts) = {
            let storage = self.storage.as_mut().ok_or(MigrateError::NotSplit)?;
            let dir = storage
                .dict_path()
                .and_then(|p| p.parent())
                .map(|p| p.to_path_buf())
                .ok_or(MigrateError::NotSplit)?;

            // 1. 备份（文件名沿用 `<库>.bak.<标记>` 约定，清理工具按这个前缀收敛）。
            // 同一秒内可以连续转存两次；`VACUUM INTO` 拒绝覆盖，撞名时追加序号，
            // 既不覆盖上一份备份，也不让第二次转存无谓失败。
            let stem = format!("user.db.bak.ext-migrate-{}", utc_timestamp_now());
            let mut backup_path = dir.join(&stem);
            let mut suffix = 1u32;
            while backup_path.exists() {
                backup_path = dir.join(format!("{stem}-{suffix}"));
                suffix += 1;
            }
            storage.backup_user_db(&backup_path)?;

            // 2. 读出全部行（含单字）。(词, 读音) 去重，频率取第一次见到的值
            let rows = storage.load_user_words()?;
            let mut freq_of: HashMap<(String, String), i64> = HashMap::new();
            for (text, pinyin, freq) in &rows {
                freq_of
                    .entry((text.clone(), pinyin.clone()))
                    .or_insert(*freq as i64);
            }
            let words: Vec<(String, String, Option<i64>)> = freq_of
                .iter()
                .map(|((text, pinyin), freq)| (text.clone(), pinyin.clone(), Some(*freq)))
                .collect();

            // 3. 写进自动分类（已经存在就往里追加）
            let label = date_label
                .map(|d| d.to_string())
                .unwrap_or_else(utc_date_today);
            let mut store = ExtDictStore::open(&ext_db_path(&dir.join("dict.db")))?;
            let category = store
                .create_category(&format!("从用户词库转存 {label}"), Some(AUTO_KIND_MIGRATED))?;
            store.insert_words(category, &words)?;

            // 4. 核对：这些 (词, 读音) 现在都在分类里。对不上就停在这里——不清空。
            //    已写进分类的那部分不用撤：它们本来就是要转存的内容。
            let have: HashSet<(String, String)> = store
                .all_words(category)?
                .into_iter()
                .map(|(text, pinyin, _)| (text, pinyin))
                .collect();
            let got = words
                .iter()
                .filter(|(text, pinyin, _)| have.contains(&(text.clone(), pinyin.clone())))
                .count();
            #[cfg(test)]
            let got = if self.ext_inject_verify_fail_for_test {
                0
            } else {
                got
            };
            if got != words.len() {
                return Err(MigrateError::Verify {
                    expected: words.len(),
                    got,
                });
            }

            // 5. 清空
            let texts: Vec<String> = freq_of
                .keys()
                .map(|(text, _)| text.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            storage.clear_user_words_and_counts_for(&texts)?;
            (words.len(), backup_path, texts)
        };

        // 6. 内存同步。其余学习数据不动。
        for text in &texts {
            self.freq.forget(text);
        }
        self.user_words.clear();
        self.pending_upserts.clear();
        self.pending_deletions.clear();
        self.pending_reading_prune.clear();
        self.dirty = false;
        self.rebuild_dict();
        self.ext_mark_dirty();
        Ok(MigrateReport { moved, backup_path })
    }
}
