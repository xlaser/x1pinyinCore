//! Engine 测试 · 扩展词库。
//!
//! 用分离布局（`dict.db` + `user.db`）且保留种子的 `x1dict_sync_hash`——合并键依赖它。
//! 全部在 test-tmp 的独立子目录里，不碰仓库种子。

use super::*;
use crate::storage::ext_cache::{rebuild, RebuildReport};
use crate::storage::ext_dict::{ext_db_path, ExtDictStore};
use crate::storage::Storage;
use std::path::{Path, PathBuf};

const SEED_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets");

/// 分离布局的测试目录：种子 → `dict.db`，预置种子搭配缓存。不建 `user.db`
/// （第一次打开引擎时建）。开一次引擎把系统词库编译缓存建好，各测试起点一致。
fn split_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = crate::test_tmp::dir().join(format!("x1_ext_{tag}_{}_{}", std::process::id(), seq));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(Path::new(SEED_DIR).join("x1pinyin.db"), dir.join("dict.db")).unwrap();
    let _ = std::fs::copy(
        Path::new(SEED_DIR).join("seed_bigram_cache.bin"),
        dir.join("seed_bigram_cache.bin"),
    );
    drop(open_at(&dir));
    dir
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn open_at(dir: &Path) -> Engine {
    Engine::open_split(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .expect("open_split")
}

fn open_system_only(dir: &Path) -> Engine {
    Engine::open_split_system_only(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .expect("open_split_system_only")
}

/// 建一个打开着的分类并写入词条（不重算）。返回分类 id。
fn add_category(dir: &Path, name: &str, words: &[(&str, &str, Option<i64>)]) -> i64 {
    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    let id = ext.create_category(name, None).unwrap();
    ext.insert_words(
        id,
        &words
            .iter()
            .map(|(t, p, f)| (t.to_string(), p.to_string(), *f))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    id
}

/// 重算（= 独立子进程做的事）。
fn do_rebuild(dir: &Path) -> Option<RebuildReport> {
    rebuild(&dir.join("dict.db"), &ext_db_path(&dir.join("dict.db"))).unwrap()
}

/// 系统词库里没有的新词及其读音，测试用。
const NEW_WORD: (&str, &str) = ("凼塅壅", "dang di yong");
/// 系统词库里已有的常用词。
const SYSTEM_WORD: (&str, &str) = ("你好", "ni hao");

#[test]
fn test_ext_test_words_assumptions() {
    let dir = split_dir("assume");
    let e = open_system_only(&dir);
    assert!(
        e.dict.find_freq(NEW_WORD.1, NEW_WORD.0).is_none(),
        "测试用的新词不能已经在系统词库里，换一个"
    );
    assert!(e.dict.find_freq(SYSTEM_WORD.1, SYSTEM_WORD.0).is_some());
    cleanup(&dir);
}

#[test]
fn test_no_ext_dict_is_off_and_same_as_before() {
    let dir = split_dir("off");
    let e = open_at(&dir);
    assert_eq!(e.ext_dict_state(), ExtDictState::Off);
    assert!(!e.ext_rebuild_pending());
    // 与「不装载合并基底」打开的引擎完全一样
    let s = open_system_only(&dir);
    assert_eq!(e.dict.entry_count(), s.dict.entry_count());
    for input in ["nihao", "dangdiyong", "ni", "zgrm"] {
        let a: Vec<_> = e
            .process(input)
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        let b: Vec<_> = s
            .process(input)
            .iter()
            .map(|c| c.text.to_string())
            .collect();
        assert_eq!(a, b, "输入 {input}");
    }
    assert!(!e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));
    cleanup(&dir);
}

#[test]
fn test_merged_base_is_active_after_rebuild() {
    let dir = split_dir("active");
    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, Some(42))]);
    do_rebuild(&dir);

    let e = open_at(&dir);
    assert_eq!(e.ext_dict_state(), ExtDictState::Active);
    assert!(!e.ext_rebuild_pending());
    let cands = e.process(NEW_WORD.1);
    assert!(
        cands.iter().any(|c| c.text.as_ref() == NEW_WORD.0),
        "合并基底装载后扩展词要能打出来"
    );
    // 频率是按字频估的，不是文件里的 42
    assert_eq!(
        e.dict.find_freq(NEW_WORD.1, NEW_WORD.0),
        Some(crate::char_freq::compute_freq(NEW_WORD.0).max(1))
    );
    // 系统词库的词频不动
    let s = open_system_only(&dir);
    assert_eq!(
        e.dict.find_freq(SYSTEM_WORD.1, SYSTEM_WORD.0),
        s.dict.find_freq(SYSTEM_WORD.1, SYSTEM_WORD.0)
    );
    // 不装载合并基底的那个引擎看不到扩展词
    assert_eq!(s.ext_dict_state(), ExtDictState::Off);
    assert!(!s
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));
    cleanup(&dir);
}

#[test]
fn test_pending_when_merged_file_not_ready_then_switch() {
    let dir = split_dir("pending");
    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    // 还没重算：启动时不能构建含扩展词的基底，标记待重算，打字照常
    let mut e = open_at(&dir);
    assert_eq!(e.ext_dict_state(), ExtDictState::Pending);
    assert!(e.ext_rebuild_pending());
    assert!(!e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));
    assert!(!e.process("nihao").is_empty(), "系统词库照常可用");

    do_rebuild(&dir);
    assert!(e.reload_x1dict_base(), "重算完成后切换应成功");
    assert_eq!(e.ext_dict_state(), ExtDictState::Active);
    assert!(e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));

    // 分类内容变了：旧文件对不上键 → 切换后回到待重算，扩展词暂时不生效
    {
        let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
        let id = ext.categories().unwrap()[0].id;
        ext.insert_words(
            id,
            &[("寅卯辰".to_string(), "yin mao chen".to_string(), None)],
        )
        .unwrap();
    }
    assert!(!e.reload_x1dict_base(), "合并文件过期时切换不算成功");
    assert_eq!(e.ext_dict_state(), ExtDictState::Pending);
    assert!(!e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));

    do_rebuild(&dir);
    assert!(e.reload_x1dict_base());
    assert_eq!(e.ext_dict_state(), ExtDictState::Active);
    cleanup(&dir);
}

#[test]
fn test_switch_keeps_pending_learning_and_user_words() {
    let dir = split_dir("keeppending");
    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    do_rebuild(&dir);
    let mut e = open_at(&dir);

    // 学一个自造词（进 pending，还没落盘），再造一个「待落盘的学习」
    e.learn("凼塅壅甲", "dang di yong jia");
    e.commit(SYSTEM_WORD.1, SYSTEM_WORD.0, Some(SYSTEM_WORD.1), true);
    assert!(e.is_user_dict_dirty(), "此时应有未落盘的学习");

    assert!(e.reload_x1dict_base());
    // 自造词仍在（用户词叠在新基底上），未落盘的学习没被丢
    assert!(e
        .process("dangdiyongjia")
        .iter()
        .any(|c| c.text.as_ref() == "凼塅壅甲"));
    assert!(
        e.is_user_dict_dirty(),
        "reload_x1dict_base 不得清 pending 学习增量"
    );
    assert_eq!(
        e.get_user_words()
            .iter()
            .filter(|(t, _, _)| t == "凼塅壅甲")
            .count(),
        1
    );
    cleanup(&dir);
}

#[test]
fn test_all_categories_closed_is_off() {
    let dir = split_dir("alloff");
    let id = add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    do_rebuild(&dir);
    assert_eq!(open_at(&dir).ext_dict_state(), ExtDictState::Active);

    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    ext.set_category_enabled(id, false).unwrap();
    // 没有打开着的分类：启动就是 Off，不提示重算
    let e = open_at(&dir);
    assert_eq!(e.ext_dict_state(), ExtDictState::Off);
    assert!(!e.ext_rebuild_pending());
    assert!(!e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));
    cleanup(&dir);
}

#[test]
fn test_corrupt_merged_file_is_pending_not_crash() {
    let dir = split_dir("corrupt");
    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    let rep = do_rebuild(&dir).unwrap();
    std::fs::write(&rep.path, b"broken").unwrap();
    let e = open_at(&dir);
    assert_eq!(
        e.ext_dict_state(),
        ExtDictState::Pending,
        "文件损坏按未命中处理"
    );
    assert!(!e.process("nihao").is_empty());
    cleanup(&dir);
}

#[test]
fn test_merged_layout_never_activates_ext() {
    // 合并布局（单库）：扩展词库不生效
    let dir = split_dir("merged_layout");
    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    let id = ext.create_category("测试分类", None).unwrap();
    ext.insert_words(
        id,
        &[(NEW_WORD.0.to_string(), NEW_WORD.1.to_string(), None)],
    )
    .unwrap();
    drop(ext);
    do_rebuild(&dir);
    let e = Engine::new_with_db(dir.join("dict.db").to_str().unwrap()).unwrap();
    assert_eq!(e.ext_dict_state(), ExtDictState::Off);
    assert!(!e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));
    cleanup(&dir);
}

// ── 分类与词条 ──

#[test]
fn test_ext_category_crud_only_dirty_when_key_changes() {
    let dir = split_dir("cat_crud");
    let mut e = open_at(&dir);
    assert!(e.ext_categories().unwrap().is_empty());

    // 新建空分类：没有词，不改变合并键 → 不触发重算
    let a = e.ext_category_create("古诗词").unwrap();
    let cats = e.ext_categories().unwrap();
    assert_eq!(cats.len(), 1);
    assert_eq!(cats[0].name, "古诗词");
    assert!(cats[0].enabled);
    assert_eq!(cats[0].word_count, 0);
    assert_eq!(e.ext_dict_state(), ExtDictState::Off);
    assert!(!e.ext_rebuild_pending(), "空分类不触发重算");

    // 改名：不触发
    e.ext_category_rename(a, "诗词").unwrap();
    assert_eq!(e.ext_categories().unwrap()[0].name, "诗词");
    assert!(!e.ext_rebuild_pending());

    // 删掉空分类：仍不触发
    let b = e.ext_category_create("临时的").unwrap();
    e.ext_category_delete(b).unwrap();
    assert_eq!(e.ext_categories().unwrap().len(), 1);
    assert!(!e.ext_rebuild_pending());

    // 空名字被拒；不存在的分类报错，不崩
    assert!(e.ext_category_create("   ").is_err());
    assert!(e.ext_category_rename(9999, "x").is_err());
    assert!(e.ext_category_delete(9999).is_err());
    assert!(e.ext_category_set_enabled(9999, false).is_err());
    assert!(e.ext_category_clear(9999).is_err());
    cleanup(&dir);
}

#[test]
fn test_ext_words_page_count_delete_clear() {
    let dir = split_dir("words");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("甲").unwrap();
    // 模拟「设置程序直连写库」，然后通知引擎
    {
        let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
        for (i, (text, pinyin)) in [
            ("子丑", "zi chou"),
            ("寅卯", "yin mao"),
            ("辰巳", "chen si"),
        ]
        .into_iter()
        .enumerate()
        {
            ext.insert_words(a, &[(text.to_string(), pinyin.to_string(), Some(i as i64))])
                .unwrap();
        }
    }
    e.ext_mark_dirty();
    assert_eq!(
        e.ext_dict_state(),
        ExtDictState::Pending,
        "有词的分类要重算"
    );

    assert_eq!(e.ext_words_count(a, None).unwrap(), 3);
    assert_eq!(
        e.ext_words_count(a, Some("yinmao")).unwrap(),
        1,
        "按去空格的读音搜"
    );
    assert_eq!(e.ext_words_count(a, Some("寅")).unwrap(), 1, "按词搜");
    assert_eq!(e.ext_words_count(a, Some("zzz")).unwrap(), 0);
    let page = e.ext_words_page(a, None, 2, 1).unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].simplified, "寅卯");
    assert_eq!(page[0].src_freq, Some(1));
    assert_eq!(page[1].src_freq, Some(2));
    assert_eq!(e.ext_words_page(a, Some("子丑"), 10, 0).unwrap().len(), 1);

    // 删词：返回删掉的条数、计数跟着变
    let n = e
        .ext_words_delete(a, &[("子丑".to_string(), "zi chou".to_string())])
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(e.ext_words_count(a, None).unwrap(), 2);
    let none = e
        .ext_words_delete(a, &[("不存在".to_string(), "bu cun zai".to_string())])
        .unwrap();
    assert_eq!(none, 0);
    // 分类里删词不写黑名单（黑名单是学习层数据，会随包分发）
    let blacklist = e.storage.as_ref().unwrap().load_blacklist().unwrap();
    assert!(!blacklist.contains("子丑"));

    // 清空：词没了、分类还在；没有有词的分类了 → 回到 Off
    e.ext_category_clear(a).unwrap();
    assert_eq!(e.ext_words_count(a, None).unwrap(), 0);
    assert!(e.ext_category_rename(a, "还是这个分类").is_ok());
    assert_eq!(e.ext_dict_state(), ExtDictState::Off);
    assert!(!e.ext_rebuild_pending());
    cleanup(&dir);
}

#[test]
fn test_ext_store_unavailable_in_merged_layout() {
    let dir = split_dir("cat_merged");
    let e = Engine::new_with_db(dir.join("dict.db").to_str().unwrap()).unwrap();
    let err = e.ext_categories().expect_err("合并布局下扩展词库不可用");
    assert!(
        err.to_string().contains("分离布局"),
        "错误要说清原因: {err}"
    );
    cleanup(&dir);
}

// ── 导入与导出 ──

#[test]
fn test_ext_import_guards_completes_reading_and_keeps_src_freq() {
    let dir = split_dir("import");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("导入测试").unwrap();
    let tsv = "词语\tpinyin\t频率\n\
               凼塅壅\tdang di yong\t123456\n\
               凼塅壅甲\tdang di yong jia\n\
               寅卯辰\tyin mao c\t9\n\
               午未\twu w\tabc\n\
               错位词\tcuo wei\t5\n";

    let preview = e.ext_import_preview(tsv, Some(a)).unwrap();
    assert_eq!(preview.skipped, 1, "字数和音节数对不上的行跳过");
    assert_eq!(preview.accepted, 4);
    assert_eq!(preview.dup_system, 0);
    assert_eq!(preview.already_present, 0);
    assert_eq!(preview.to_insert(), 4);

    let rep = e.ext_import(a, tsv, Some("我的词库.tsv")).unwrap();
    assert_eq!(rep.category_id, a);
    assert_eq!(rep.imported, 4);
    assert_eq!(rep.skipped, 1);
    assert_eq!(e.ext_dict_state(), ExtDictState::Pending, "导入后要重算");

    let words = e.ext_words_page(a, None, 10, 0).unwrap();
    let of = |t: &str| words.iter().find(|w| w.simplified == t).unwrap();
    assert_eq!(of("凼塅壅").pinyin, "dang di yong");
    assert_eq!(of("凼塅壅").src_freq, Some(123_456), "文件里的频率原样记下");
    assert_eq!(of("凼塅壅甲").src_freq, None, "没有频率列就是空");
    assert_eq!(
        of("寅卯辰").pinyin,
        "yin mao chen",
        "简拼段按词库补全成完整全拼"
    );
    assert_eq!(of("午未").pinyin, "wu wei");
    assert_eq!(of("午未").src_freq, None, "不是整数的频率当没有");
    assert!(words.iter().all(|w| w.simplified != "错位词"));
    assert_eq!(
        e.ext_categories().unwrap()[0].source_name.as_deref(),
        Some("我的词库.tsv")
    );

    // 重复导入幂等：一条都不新增
    let again = e.ext_import(a, tsv, None).unwrap();
    assert_eq!(again.imported, 0);
    let preview = e.ext_import_preview(tsv, Some(a)).unwrap();
    assert_eq!(preview.already_present, 4);
    assert_eq!(preview.to_insert(), 0);

    // 与系统词库重复的条目：预览里算出来，照样存进分类
    let tsv2 = format!("{}\t{}\t1\n", SYSTEM_WORD.0, SYSTEM_WORD.1);
    let preview = e.ext_import_preview(&tsv2, Some(a)).unwrap();
    assert_eq!(preview.dup_system, 1);
    e.ext_import(a, &tsv2, None).unwrap();
    assert_eq!(e.ext_words_count(a, None).unwrap(), 5);
    cleanup(&dir);
}

/// 导入/预览的进度回调（Windows 后台进度条的基础契约）：
/// 预览只报解析阶段且结尾 total/total；导入按批推进 Writing，单调不减、最终 done==total。
#[test]
fn test_ext_import_progress_reports_parse_and_batches() {
    let dir = split_dir("import_progress");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("进度").unwrap();
    const CH: [(&str, &str); 10] = [
        ("我", "wo"),
        ("你", "ni"),
        ("他", "ta"),
        ("好", "hao"),
        ("是", "shi"),
        ("在", "zai"),
        ("有", "you"),
        ("人", "ren"),
        ("大", "da"),
        ("小", "xiao"),
    ];
    // 10^4 = 10000 个 4 字组合，取 6000 条 → 跨 2 个 5000 行写库批次
    let mut tsv = String::new();
    let mut n = 0usize;
    'outer: for &(a1, a1_py) in &CH {
        for &(b, b_py) in &CH {
            for &(c, c_py) in &CH {
                for &(d, d_py) in &CH {
                    tsv.push_str(&format!("{a1}{b}{c}{d}\t{a1_py} {b_py} {c_py} {d_py}\n"));
                    n += 1;
                    if n >= 6000 {
                        break 'outer;
                    }
                }
            }
        }
    }
    // 预览：只有 Parsing，结尾 done_bytes == total_bytes > 0
    let mut preview_events: Vec<ExtImportStage> = Vec::new();
    let pv = e
        .ext_import_preview_with_progress(&tsv, Some(a), &mut |st| preview_events.push(st))
        .unwrap();
    assert!(pv.accepted >= 5000, "accepted={}", pv.accepted);
    assert!(
        preview_events
            .iter()
            .all(|s| matches!(s, ExtImportStage::Parsing { .. })),
        "预览只报解析阶段：{preview_events:?}"
    );
    match preview_events.last() {
        Some(ExtImportStage::Parsing {
            done_bytes,
            total_bytes,
        }) => {
            assert_eq!(done_bytes, total_bytes);
            assert!(*total_bytes > 0);
        }
        other => panic!("缺少解析进度收尾：{other:?}"),
    }
    // 导入：Parsing + Writing（0/total 起、按批推进、单调不减、最后 done==total）
    let mut events: Vec<ExtImportStage> = Vec::new();
    let rep = e
        .ext_import_with_progress(a, &tsv, None, &mut |st| events.push(st))
        .unwrap();
    assert!(rep.imported >= 5000, "imported={}", rep.imported);
    let writes: Vec<(usize, usize)> = events
        .iter()
        .filter_map(|s| match s {
            ExtImportStage::Writing { done, total } => Some((*done, *total)),
            _ => None,
        })
        .collect();
    assert!(
        writes.len() >= 3,
        "6000 条应跨两批（0 + 2 次按批回调）：{writes:?}"
    );
    assert_eq!(writes[0].0, 0, "写入进度从 0 开始");
    let total = writes[0].1;
    assert_eq!(total, writes.last().unwrap().1, "total 恒定");
    assert!(
        writes.windows(2).all(|w| w[0].0 <= w[1].0),
        "单调不减：{writes:?}"
    );
    assert_eq!(writes.last().unwrap().0, total, "最终 done == total");
    cleanup(&dir);
}

#[test]
fn test_ext_export_three_columns_and_roundtrip() {
    let dir = split_dir("export");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("导出").unwrap();
    e.ext_import(
        a,
        "凼塅壅\tdang di yong\t123456\n凼塅壅甲\tdang di yong jia\n",
        None,
    )
    .unwrap();

    let out = e.ext_export_tsv(a).unwrap();
    assert_eq!(
        out,
        "凼塅壅\tdang di yong\t123456\n凼塅壅甲\tdang di yong jia\t\n"
    );

    // 导出的东西再导入另一个分类，导出结果逐字相同
    let b = e.ext_category_create("回导").unwrap();
    e.ext_import(b, &out, None).unwrap();
    assert_eq!(e.ext_export_tsv(b).unwrap(), out);

    // 导出没有词的分类得到空串；导出不存在的分类报错
    let c = e.ext_category_create("空的").unwrap();
    assert_eq!(e.ext_export_tsv(c).unwrap(), "");
    assert!(e.ext_export_tsv(9999).is_err());
    // 往不存在的分类导入：报错，不悄悄建一个
    assert!(e
        .ext_import(9999, "凼塅壅\tdang di yong\t1\n", None)
        .is_err());
    cleanup(&dir);
}

// ── 预览去重 / 半途失败也要标脏 ──

#[test]
fn test_ext_import_preview_dedupes_duplicate_keys_within_file() {
    let dir = split_dir("dup_in_file");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("重复键").unwrap();
    // 同一个 (词, 读音) 在文件里出现两次：只有第一次会真正入库（INSERT OR IGNORE）
    let tsv = "凼塅壅\tdang di yong\n凼塅壅\tdang di yong\t5\n凼塅壅甲\tdang di yong jia\n";

    let preview = e.ext_import_preview(tsv, Some(a)).unwrap();
    assert_eq!(preview.accepted, 3, "有效行数不变，重复行也是有效行");
    assert_eq!(preview.dup_in_file, 1);
    assert_eq!(preview.already_present, 0);
    assert_eq!(preview.to_insert(), 2, "确认框上的新增数必须按去重后的算");

    let rep = e.ext_import(a, tsv, None).unwrap();
    assert_eq!(rep.imported, 2, "实际新增与预览一致");
    // 频率保留先导入的那一行（第一行没有频率列）
    assert_eq!(
        e.ext_export_tsv(a).unwrap(),
        "凼塅壅\tdang di yong\t\n凼塅壅甲\tdang di yong jia\t\n"
    );

    // 再预览同一文件：唯一键都已在分类里，to_insert = 0
    let preview = e.ext_import_preview(tsv, Some(a)).unwrap();
    assert_eq!(preview.accepted, 3);
    assert_eq!(preview.dup_in_file, 1);
    assert_eq!(preview.already_present, 2);
    assert_eq!(preview.to_insert(), 0);
    cleanup(&dir);
}

#[test]
fn test_ext_import_partial_failure_still_marks_dirty() {
    let dir = split_dir("partial");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("半途").unwrap();
    assert_eq!(e.ext_dict_state(), ExtDictState::Off);

    // 故障注入：对第二个词的 INSERT 建触发器 RAISE(FAIL)。生产代码不改、不加测试钩子，
    // 失败由 SQLite 自己抛出——与真实的中途 I/O 错误走同一条路径。
    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    ext.raw_execute(
        "CREATE TRIGGER fail_second BEFORE INSERT ON ext_words
         WHEN NEW.simplified = '凼塅壅甲'
         BEGIN SELECT RAISE(FAIL, 'boom'); END;",
    )
    .unwrap();
    drop(ext);

    let tsv = "凼塅壅\tdang di yong\n凼塅壅甲\tdang di yong jia\n";
    // 批次大小 1：第一批提交成功，第二批撞上触发器失败
    let err = e.ext_import_with_batch_rows(a, tsv, None, 1).unwrap_err();
    assert!(
        err.to_string().contains("已写入 1 条"),
        "错误要带已写入条数: {err}"
    );
    assert_eq!(
        e.ext_words_count(a, None).unwrap(),
        1,
        "第一批已提交，不回滚"
    );
    assert_eq!(
        e.ext_dict_state(),
        ExtDictState::Pending,
        "半途失败也必须标脏：库里已有新词，不能停在 Off/Active"
    );
    assert!(e.ext_rebuild_pending());

    // 解除故障后重跑同一文件：幂等续传，只补进第二个词
    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    ext.raw_execute("DROP TRIGGER fail_second").unwrap();
    drop(ext);
    let rep = e.ext_import(a, tsv, None).unwrap();
    assert_eq!(rep.imported, 1);
    assert_eq!(e.ext_words_count(a, None).unwrap(), 2);
    cleanup(&dir);
}

// ── 用户词库上限（导入）──

/// 从系统词库取前 n 个「纯汉字、2–3 字、字数 = 音节数」的词的 (词, 读音)，当作
/// 用户词库的填充。同一条 SQL 同一个顺序，所以两次调用前缀一致。
fn system_words(e: &Engine, n: usize) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen_text = std::collections::HashSet::new();
    e.storage
        .as_ref()
        .unwrap()
        .for_each_trie_word(|pinyin, text, _, _| {
            let hanzi = text.chars().count();
            if out.len() < n
                && (2..=3).contains(&hanzi)
                && text.chars().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
                && pinyin.split_whitespace().count() == hanzi
                && seen_text.insert(text.to_string())
            {
                // 填充助手按唯一文本取词，保证 reload 后 user_words.len() == n；
                // 同词多读音各算一行的口径由独立测试覆盖。
                out.push((text.to_string(), pinyin.to_string()));
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(out.len(), n, "系统词库里的填充词不够");
    out
}

/// 直接写库把用户词库填到 n 个词，再重载进内存。
fn fill_user_words(e: &mut Engine, n: usize) {
    let entries: Vec<(String, String, u32)> = system_words(e, n)
        .into_iter()
        .map(|(t, p)| (t, p, 3))
        .collect();
    e.storage
        .as_mut()
        .unwrap()
        .import_user_words(&entries, false)
        .unwrap();
    e.reload_user_state().unwrap();
    assert_eq!(e.user_words.len(), n);
}

fn to_tsv(words: &[(String, String)]) -> String {
    words
        .iter()
        .map(|(t, p)| format!("{t}\t{p}\t1\n"))
        .collect()
}

#[test]
fn test_import_over_limit_is_rejected_and_writes_nothing() {
    let dir = split_dir("limit_reject");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 9_000);
    let more = system_words(&e, 10_500)[9_000..].to_vec();

    let err = e.import_user_dict_tsv(&to_tsv(&more), true).unwrap_err();
    assert!(
        matches!(
            err,
            ImportUserDictError::LimitExceeded {
                count: 9_000,
                new: 1_500,
                limit: 10_000
            }
        ),
        "{err:?}"
    );
    assert_eq!(e.user_words.len(), 9_000, "整份拒绝，一条都没写");
    drop(e);
    let st = Storage::open_split(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(st.user_words_count().unwrap(), 9_000, "库里也没有多出来");
    cleanup(&dir);
}

#[test]
fn test_import_counts_only_rows_that_are_new() {
    let dir = split_dir("limit_new_only");
    let mut e = open_at(&dir);
    let fill = system_words(&e, 9_000);
    fill_user_words(&mut e, 9_000);
    let more = system_words(&e, 9_900)[9_000..].to_vec();

    // 900 条重复的 + 900 条新的：只算新增的 900，允许
    let mut lines = to_tsv(&fill[..900]);
    lines.push_str(&to_tsv(&more));
    let n = e.import_user_dict_tsv(&lines, true).unwrap();
    assert_eq!(n, 1_800, "返回值是写入的条数（含重复行，频率累加）");
    assert_eq!(e.user_words.len(), 9_900);
    cleanup(&dir);
}

#[test]
fn test_import_replace_mode_checks_its_own_size() {
    let dir = split_dir("limit_replace");
    let mut e = open_at(&dir);
    let words = system_words(&e, 10_001);
    let err = e.import_user_dict_tsv(&to_tsv(&words), false).unwrap_err();
    assert!(matches!(
        err,
        ImportUserDictError::LimitExceeded {
            count: 0,
            new: 10_001,
            limit: 10_000
        }
    ));
    // 正好一万条：允许
    e.import_user_dict_tsv(&to_tsv(&words[..10_000]), false)
        .unwrap();
    assert_eq!(e.user_words.len(), 10_000);
    cleanup(&dir);
}

#[test]
fn test_user_words_limit_state() {
    let dir = split_dir("limit_state");
    let mut e = open_at(&dir);
    assert_eq!(e.user_words_limit_state(), (0, 10_000));
    fill_user_words(&mut e, 12);
    assert_eq!(e.user_words_limit_state(), (12, 10_000));
    cleanup(&dir);
}

#[test]
fn test_user_words_limit_counts_each_reading_as_a_row() {
    let dir = split_dir("limit_readings");
    let mut e = open_at(&dir);
    e.import_user_words(
        &[
            ("主角".to_string(), "zhu jiao".to_string(), 1),
            ("主角".to_string(), "zhu jue".to_string(), 1),
        ],
        true,
    );
    assert_eq!(e.get_user_words().len(), 2);
    assert_eq!(e.user_words_limit_state(), (2, 10_000));
    cleanup(&dir);
}

#[test]
fn test_import_user_words_rejects_whole_batch_and_counts_unique_new_rows() {
    let dir = split_dir("limit_batch");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 9_999);
    let more = system_words(&e, 10_001)[9_999..].to_vec();
    let entries: Vec<(String, String, u32)> = more
        .iter()
        .map(|(text, pinyin)| (text.clone(), pinyin.clone(), 1))
        .collect();

    // 只剩一个名额却导入两个新词：两个都不能进来，不能只写第一个。
    e.import_user_words(&entries, true);
    assert_eq!(e.user_words_limit_state(), (9_999, 10_000));
    assert!(e
        .get_user_words()
        .iter()
        .all(|(text, _, _)| text != &more[0].0));
    assert!(e
        .get_user_words()
        .iter()
        .all(|(text, _, _)| text != &more[1].0));

    // 同一个新键在文件里重复两次只占一行，正好填满第一万条时允许。
    e.import_user_words(&[entries[0].clone(), entries[0].clone()], true);
    assert_eq!(e.user_words_limit_state(), (10_000, 10_000));
    e.import_user_words(&entries[1..], true);
    assert_eq!(e.user_words_limit_state(), (10_000, 10_000));
    assert!(e
        .get_user_words()
        .iter()
        .all(|(text, _, _)| text != &more[1].0));
    cleanup(&dir);
}

#[test]
fn test_ffi_import_over_limit_returns_minus_two_and_writes_nothing() {
    unsafe extern "C" {
        fn x1_engine_import_user_dict(
            ptr: *mut core::ffi::c_void,
            tsv: *const core::ffi::c_char,
            merge: i32,
        ) -> i32;
    }
    let dir = split_dir("limit_ffi");
    let e = open_at(&dir);
    let words = system_words(&e, 10_001);
    let tsv = std::ffi::CString::new(to_tsv(&words)).unwrap();
    let mut ffi_engine = crate::ffi::X1Engine { inner: e };

    let result = unsafe {
        x1_engine_import_user_dict(
            (&mut ffi_engine as *mut crate::ffi::X1Engine).cast(),
            tsv.as_ptr(),
            0,
        )
    };
    assert_eq!(result, -2);
    assert_eq!(ffi_engine.inner.user_words_limit_state(), (0, 10_000));
    drop(ffi_engine);
    let st = Storage::open_split(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(st.user_words_count().unwrap(), 0);
    cleanup(&dir);
}

#[test]
fn test_import_user_words_preserves_sequential_reading_completion() {
    let dir = split_dir("limit_reading_order");
    let mut e = open_at(&dir);
    const DEPENDENT_WORD: (&str, &str) = ("凼塅壅甲", "d d y j");

    // 构造前提：前一个三字词未插入时，后一个词只能逐字补成 duan 的读法；
    // 前词插入后，三字整词 + 单字的两段方案应优先，改补成 di 的读法。
    assert_eq!(
        e.full_reading(DEPENDENT_WORD.0, DEPENDENT_WORD.1),
        "dang duan yong jia",
        "构造失效：前词未插入时应只能按单字补全"
    );

    e.import_user_words(
        &[
            (NEW_WORD.0.to_string(), NEW_WORD.1.to_string(), 1),
            (
                DEPENDENT_WORD.0.to_string(),
                DEPENDENT_WORD.1.to_string(),
                1,
            ),
        ],
        true,
    );

    assert_eq!(
        e.user_words.get(NEW_WORD.0),
        Some(&vec![NEW_WORD.1.to_string()])
    );
    assert_eq!(
        e.user_words.get(DEPENDENT_WORD.0),
        Some(&vec!["dang di yong jia".to_string()]),
        "不超限时必须保留旧版逐条「补全 → 插入」的顺序语义"
    );
    assert_eq!(e.user_words_limit_state(), (2, 10_000));
    cleanup(&dir);
}

#[test]
fn test_import_user_words_duplicate_completed_rows_and_trial_rollback() {
    let dir = split_dir("limit_trial");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 9_999);
    const DUPLICATE: (&str, &str) = ("凼塅壅甲", "d d y j");
    let entry = (DUPLICATE.0.to_string(), DUPLICATE.1.to_string(), 1);

    // 两条相同的简拼在顺序补全后是同一个 (词, 读音)，只新增第一万行。
    e.import_user_words(&[entry.clone(), entry], true);
    assert_eq!(e.user_words_limit_state(), (10_000, 10_000));
    assert_eq!(
        e.user_words.get(DUPLICATE.0),
        Some(&vec!["dang duan yong jia".to_string()]),
        "重复简拼只能留下一个读音行"
    );
    let freq_before = e.dict.find_freq("dang duan yong jia", DUPLICATE.0);
    assert_eq!(
        freq_before,
        Some(crate::char_freq::compute_freq(DUPLICATE.0).max(1)),
        "合法导入的新词应按字频推得基础频率"
    );

    // 下一次试做实际有两个新键，超限拒绝后必须回滚词典，不能留下试做词。
    e.import_user_words(
        &[
            (NEW_WORD.0.to_string(), NEW_WORD.1.to_string(), 1),
            ("凼塅壅乙".to_string(), "d d y y".to_string(), 1),
        ],
        true,
    );
    assert_eq!(e.user_words_limit_state(), (10_000, 10_000));
    assert!(!e.user_words.contains_key(NEW_WORD.0));
    assert!(
        e.dict.find_freq(NEW_WORD.1, NEW_WORD.0).is_none(),
        "超限回滚后词典里不能残留试做的新词"
    );
    assert!(
        e.dict
            .find_freq("dang duan yong jia", DUPLICATE.0)
            .is_some(),
        "回滚不能撤掉前一次合法导入的词"
    );
    assert_eq!(
        e.dict.find_freq("dang duan yong jia", DUPLICATE.0),
        freq_before,
        "回滚后已有用户词的基础频率必须与导入前完全一致"
    );

    e.flush().unwrap();
    drop(e);
    let st = Storage::open_split(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(st.user_words_count().unwrap(), 10_000);
    cleanup(&dir);
}

// ── 用户词库上限（满了自动挪）──

#[test]
fn test_full_user_words_evicts_oldest_batch_on_flush() {
    let dir = split_dir("evict");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, Engine::USER_WORDS_MAX);
    assert!(!e.user_words_overflow);

    // 会被挪走的：最近一次写入时间最旧的 2000 个词
    let victims = e
        .storage
        .as_ref()
        .unwrap()
        .user_words_oldest_texts(Engine::USER_WORDS_EVICT_BATCH)
        .unwrap();
    assert_eq!(victims.len(), Engine::USER_WORDS_EVICT_BATCH);

    // 又学一个新词：照学（不能丢用户刚造的词），并记下「满了」
    e.learn("凼塅壅乙", "dang di yong yi");
    assert!(e.user_words.contains_key("凼塅壅乙"), "新词照学");
    assert!(e.user_words_overflow, "记下待挪出");

    // 给一个将被挪出的词记一次选择：挪出后选词计数要保留
    let counted = victims[0].clone();
    e.freq.record(&counted);

    e.flush().unwrap();
    assert!(!e.user_words_overflow, "挪完清标记");
    assert_eq!(
        e.user_words.len(),
        Engine::USER_WORDS_MAX - Engine::USER_WORDS_EVICT_BATCH + 1,
        "挪走一批，新词留下"
    );
    assert!(
        e.user_words.contains_key("凼塅壅乙"),
        "刚学的新词不能被挪走"
    );
    for v in &victims {
        assert!(!e.user_words.contains_key(v), "{v} 应被挪出用户词库");
    }
    assert!(
        e.flush_breakdown().contains("evict="),
        "分段计时里能看到挪出"
    );

    // 挪出的词进了自动分类，打开着；频率记的是原来的 user_freq
    let ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    let cat = ext
        .find_auto("evicted")
        .unwrap()
        .expect("自动分类「从用户词库挪出的词」");
    assert!(cat.enabled);
    assert!(ext.word_count(cat.id).unwrap() >= victims.len() as i64);
    let (text, _, freq) = ext.all_words(cat.id).unwrap().remove(0);
    assert!(victims.contains(&text));
    assert_eq!(freq, Some(3), "频率记的是它在用户词库里的值");
    assert_eq!(
        e.ext_dict_state(),
        ExtDictState::Pending,
        "有词的分类要重算"
    );

    // 选词计数保留：挪出的词仍算「选过的词」
    assert!(
        e.freq_counts_contains_for_test(&counted),
        "挪出不删选词计数"
    );

    // 再落盘一次：不会重复挪
    e.flush().unwrap();
    assert_eq!(
        e.user_words.len(),
        Engine::USER_WORDS_MAX - Engine::USER_WORDS_EVICT_BATCH + 1
    );

    // 库里也少了：重启后一致
    drop(e);
    let st = Storage::open_split(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        st.user_words_count().unwrap(),
        (Engine::USER_WORDS_MAX - Engine::USER_WORDS_EVICT_BATCH + 1) as i64
    );
    cleanup(&dir);
}

#[test]
fn test_user_words_oldest_texts_orders_by_write_time() {
    let dir = split_dir("oldest");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 12);
    let (first, last) = {
        let st = e.storage.as_mut().unwrap();
        // 12 个词是同一时刻写的；把字典序最后一个标成「很久以前」、第一个标成「刚刚」
        let mut texts = st.user_words_oldest_texts(12).unwrap();
        let first = texts.remove(0);
        let last = texts.pop().unwrap();
        st.raw_user_words_execute(
            "UPDATE user_words SET updated_at = 100 WHERE text = ?1",
            &last,
        )
        .unwrap();
        st.raw_user_words_execute(
            "UPDATE user_words SET updated_at = 4000000000 WHERE text = ?1",
            &first,
        )
        .unwrap();
        (first, last)
    };
    let st = e.storage.as_ref().unwrap();
    let order = st.user_words_oldest_texts(12).unwrap();
    assert_eq!(order[0], last, "写入时间最旧的排第一");
    assert_eq!(order[11], first, "刚刚写过的排最后");
    assert_eq!(st.user_words_oldest_texts(3).unwrap().len(), 3);
    cleanup(&dir);
}

#[test]
fn test_learning_overflow_limit_counts_each_reading_as_a_row() {
    let dir = split_dir("overflow_reading_rows");
    let mut e = open_at(&dir);
    let entries: Vec<(String, String, u32)> = system_words(&e, 5_000)
        .into_iter()
        .flat_map(|(text, pinyin)| {
            // 人造第二个合法全拼读音：只换首个音节，保证 (text, pinyin) 键不同。
            // 这是直接写测试库的学习夹具，不拿人造读音走生产学习入口。
            let first = pinyin.split_whitespace().next().unwrap();
            let replacement = if first == "yi" { "wu" } else { "yi" };
            let second = std::iter::once(replacement)
                .chain(pinyin.split_whitespace().skip(1))
                .collect::<Vec<_>>()
                .join(" ");
            vec![(text.clone(), pinyin, 3), (text, second, 3)]
        })
        .collect();
    e.storage
        .as_mut()
        .unwrap()
        .import_user_words(&entries, false)
        .unwrap();
    e.reload_user_state().unwrap();
    assert_eq!(e.user_words.len(), 5_000, "5000 个不同文本");
    assert_eq!(
        e.user_words_limit_state(),
        (Engine::USER_WORDS_MAX, Engine::USER_WORDS_MAX),
        "每词两个读音，已经占满 10000 行"
    );

    e.learn(NEW_WORD.0, NEW_WORD.1);
    assert!(e.user_words.contains_key(NEW_WORD.0), "新词照学");
    assert!(
        e.user_words_overflow,
        "满的是行数而不是不同文本数：5000 词 × 2 读音也必须触发挪出"
    );
    cleanup(&dir);
}

#[test]
fn test_flush_retries_eviction_after_first_failure() {
    let dir = split_dir("evict_retry");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, Engine::USER_WORDS_MAX);
    e.learn(NEW_WORD.0, NEW_WORD.1);
    assert!(e.user_words_overflow);

    // 让自动分类的第一条 INSERT 就失败；不往生产代码里加故障注入钩子。
    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    ext.raw_execute(
        "CREATE TRIGGER fail_evict BEFORE INSERT ON ext_words
         BEGIN SELECT RAISE(FAIL, 'boom'); END;",
    )
    .unwrap();
    drop(ext);

    e.flush().unwrap();
    assert!(e.user_words_overflow, "失败后必须留下待挪出标记");
    assert_eq!(
        e.user_words.len(),
        Engine::USER_WORDS_MAX + 1,
        "扩展库没写入时用户词一个都不能少"
    );
    assert!(
        !e.dirty && e.pending_upserts.is_empty(),
        "构造场景：其它落盘状态已经干净"
    );

    let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    ext.raw_execute("DROP TRIGGER fail_evict").unwrap();
    drop(ext);

    // 没有新学习、没有其它脏数据，第二次 flush 也必须真正重试。
    e.flush().unwrap();
    assert!(!e.user_words_overflow, "第二次 flush 重试成功");
    assert_eq!(
        e.user_words.len(),
        Engine::USER_WORDS_MAX - Engine::USER_WORDS_EVICT_BATCH + 1
    );
    assert!(e.flush_breakdown().contains("evict="));
    let ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    let cat = ext.find_auto("evicted").unwrap().unwrap();
    assert_eq!(ext.word_count(cat.id).unwrap(), 2_000);
    cleanup(&dir);
}

#[test]
fn test_zero_eviction_has_no_evict_breakdown() {
    let dir = split_dir("evict_zero");
    let mut e = open_at(&dir);
    assert_eq!(e.user_words_limit_state().0, 0);
    // 构造「有待挪出标记、库里却没有词」的边界：空耗标记要清，但不能冒充实际挪出。
    e.user_words_overflow = true;
    e.flush().unwrap();
    assert!(!e.user_words_overflow, "没有可挪词也处理完，避免反复空跑");
    assert!(
        !e.flush_breakdown().contains("evict="),
        "挪出 0 个词不应出现 evict 分段"
    );
    cleanup(&dir);
}

// ── 一键转存 ──

fn open_storage(dir: &Path) -> Storage {
    Storage::open_split(
        dir.join("dict.db").to_str().unwrap(),
        dir.join("user.db").to_str().unwrap(),
    )
    .unwrap()
}

/// 只读打开一个库文件数某张表的行数（不建表、不改它——备份文件只能这样看）。
fn readonly_count(db: &Path, table: &str) -> i64 {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn test_migrate_backs_up_moves_and_clears_only_user_words() {
    let dir = split_dir("migrate");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 30);
    // 亲手选过一个系统词（它不在 user_words 里）：它的选词计数要保留
    e.commit(SYSTEM_WORD.1, SYSTEM_WORD.0, Some(SYSTEM_WORD.1), true);
    let sys_count = e.freq_count_for_test(SYSTEM_WORD.0);
    assert!(sys_count > 0);
    // 给一个自造词也记了选词次数
    let made = e.user_words.keys().next().unwrap().clone();
    e.freq.record(&made);
    e.flush().unwrap();

    let rep = e.migrate_user_words_to_ext(Some("2026-12-12")).unwrap();
    assert_eq!(rep.moved, 30);

    // 备份落盘了，里面有原来的 30 行和当时的选词计数
    assert!(rep.backup_path.exists(), "先备份");
    assert!(
        rep.backup_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("user.db.bak.ext-migrate-"),
        "备份名沿用 <库>.bak.<标记> 约定: {}",
        rep.backup_path.display()
    );
    assert_eq!(readonly_count(&rep.backup_path, "user_words"), 30);
    assert_eq!(
        readonly_count(&rep.backup_path, "user_counts"),
        31,
        "两个计数都在：系统词 + 自造词"
    );

    // 内存：用户词库空了；系统词的选词计数还在，自造词的没了（设计如此）
    assert!(e.user_words.is_empty());
    assert!(e.get_user_words().is_empty());
    assert_eq!(
        e.freq_count_for_test(SYSTEM_WORD.0),
        sys_count,
        "亲手选过的系统词仍然优先"
    );
    assert!(
        !e.freq_counts_contains_for_test(&made),
        "自造词不再有「选过」的优先"
    );

    // 库里：user_words 空；user_counts 只剩系统词那一行；黑名单、输入映射这些学习表没被动
    let st = open_storage(&dir);
    assert_eq!(st.user_words_count().unwrap(), 0);
    assert_eq!(st.load_counts().unwrap().len(), 1);
    assert_eq!(st.load_blacklist().unwrap().len(), 0);
    drop(st);

    // 转存进了自动分类
    let ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    let cat = ext.find_auto("migrated").unwrap().expect("自动分类");
    assert_eq!(cat.name, "从用户词库转存 2026-12-12");
    assert!(cat.enabled);
    assert_eq!(ext.word_count(cat.id).unwrap(), 30);
    assert_eq!(
        e.ext_dict_state(),
        ExtDictState::Pending,
        "有词的分类要重算"
    );

    // 重启后一致
    drop(e);
    let e2 = open_at(&dir);
    assert!(e2.get_user_words().is_empty());
    assert_eq!(e2.user_words_limit_state().0, 0);
    cleanup(&dir);
}

#[test]
fn test_migrate_verify_failure_keeps_user_words() {
    let dir = split_dir("migrate_fail");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 5);
    e.ext_inject_verify_fail_for_test = true;
    let err = e.migrate_user_words_to_ext(None).unwrap_err();
    assert!(
        matches!(
            err,
            MigrateError::Verify {
                expected: 5,
                got: 0
            }
        ),
        "{err:?}"
    );
    assert_eq!(e.user_words.len(), 5, "核对不过：不清空");
    assert_eq!(
        open_storage(&dir).user_words_count().unwrap(),
        5,
        "库里也没动"
    );
    cleanup(&dir);
}

#[test]
fn test_migrate_twice_appends_into_the_same_auto_category() {
    let dir = split_dir("migrate_twice");
    let mut e = open_at(&dir);
    fill_user_words(&mut e, 20);
    e.migrate_user_words_to_ext(Some("2026-12-12")).unwrap();
    // 中间又学了 10 个
    fill_user_words(&mut e, 10);
    let rep = e.migrate_user_words_to_ext(Some("2026-12-13")).unwrap();
    let ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
    let cats = ext.categories().unwrap();
    assert_eq!(cats.len(), 1, "同一种自动分类只有一个");
    assert_eq!(cats[0].name, "从用户词库转存 2026-12-12", "第二次不改名");
    // 第二次的 10 个词是第一次那 20 个的前 10 个（同一个填充来源）→ 都是重复，不新增
    assert_eq!(rep.moved, 10);
    assert_eq!(ext.word_count(cats[0].id).unwrap(), 20);
    assert!(e.user_words.is_empty());
    cleanup(&dir);
}

#[test]
fn test_migrate_requires_split_layout() {
    let dir = split_dir("migrate_merged");
    let mut e = Engine::new_with_db(dir.join("dict.db").to_str().unwrap()).unwrap();
    assert!(matches!(
        e.migrate_user_words_to_ext(None),
        Err(MigrateError::NotSplit)
    ));
    cleanup(&dir);
}

// ── 学习语义与运行信息 ──

#[test]
fn test_picking_ext_word_counts_but_never_enters_user_words() {
    let dir = split_dir("learn_ext");
    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    do_rebuild(&dir);
    let mut e = open_at(&dir);
    assert_eq!(e.ext_dict_state(), ExtDictState::Active);

    e.commit(NEW_WORD.1, NEW_WORD.0, Some(NEW_WORD.1), true);
    assert!(e.freq_counts_contains_for_test(NEW_WORD.0), "选过要记住");
    assert!(!e.user_words.contains_key(NEW_WORD.0), "不写 user_words");
    assert_eq!(e.user_words_limit_state().0, 0, "不占用户词库的名额");
    assert!(
        !e.storage
            .as_ref()
            .unwrap()
            .load_blacklist()
            .unwrap()
            .contains(NEW_WORD.0),
        "正常选词不写黑名单"
    );
    cleanup(&dir);
}

#[test]
fn test_removing_ext_word_hides_it_without_touching_system_rev() {
    let dir = split_dir("remove_ext");
    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    do_rebuild(&dir);
    let mut e = open_at(&dir);
    let rev_before = e
        .storage
        .as_ref()
        .unwrap()
        .get_seed_meta("x1dict_rev")
        .unwrap();
    assert!(e
        .process(NEW_WORD.1)
        .iter()
        .any(|c| c.text.as_ref() == NEW_WORD.0));

    e.remove(NEW_WORD.0); // 整词删除手势
    assert!(
        !e.process(NEW_WORD.1)
            .iter()
            .any(|c| c.text.as_ref() == NEW_WORD.0),
        "删词对扩展词生效"
    );
    assert!(e
        .storage
        .as_ref()
        .unwrap()
        .load_blacklist()
        .unwrap()
        .contains(NEW_WORD.0));
    let rev_after = e
        .storage
        .as_ref()
        .unwrap()
        .get_seed_meta("x1dict_rev")
        .unwrap();
    assert_eq!(
        rev_before, rev_after,
        "这个词不在系统词库里：系统词库没变，版本号不该动"
    );
    assert!(!e.ext_rebuild_pending(), "所以也不需要重算");
    cleanup(&dir);
}

#[test]
fn test_runtime_stats_carry_ext_state() {
    let dir = split_dir("stats");
    let off = open_at(&dir).runtime_stats();
    assert!(!off.ext_dict_active);
    assert!(!off.ext_rebuild_pending);

    add_category(&dir, "测试分类", &[(NEW_WORD.0, NEW_WORD.1, None)]);
    let pending = open_at(&dir).runtime_stats();
    assert!(!pending.ext_dict_active);
    assert!(pending.ext_rebuild_pending);

    do_rebuild(&dir);
    let active = open_at(&dir).runtime_stats();
    assert!(active.ext_dict_active);
    assert!(!active.ext_rebuild_pending);
    // 词条总数 = 系统词库的条数 + 生效的扩展词
    assert_eq!(active.dict_entries, off.dict_entries + 1);
    cleanup(&dir);
}

// ── 性能守护（release 下跑，看数字；断言很宽，防退化到秒级）──
//
//   cargo test -p x1core --release --lib bench_ext_merged_startup -- --nocapture

/// 合成 n 条系统词库里没有的新词：四个生僻字 + 各自固定的合法音节。
fn synthetic_ext_words(n: usize) -> Vec<(String, String, Option<i64>)> {
    const POOL: [(&str, &str); 24] = [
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
        ("子", "zi"),
        ("丑", "chou"),
        ("寅", "yin"),
        ("卯", "mao"),
        ("辰", "chen"),
        ("巳", "si"),
        ("午", "wu"),
        ("未", "wei"),
        ("申", "shen"),
        ("酉", "you"),
        ("戌", "xu"),
        ("亥", "hai"),
    ];
    let mut words = Vec::with_capacity(n);
    (|| {
        for a in POOL {
            for b in POOL {
                for c in POOL {
                    for d in POOL {
                        if words.len() >= n {
                            return;
                        }
                        words.push((
                            format!("{}{}{}{}", a.0, b.0, c.0, d.0),
                            format!("{} {} {} {}", a.1, b.1, c.1, d.1),
                            None,
                        ));
                    }
                }
            }
        }
    })();
    assert_eq!(words.len(), n);
    words
}

#[test]
fn bench_ext_merged_startup() {
    let dir = split_dir("bench_startup");
    const N: usize = 50_000;
    {
        let mut ext = ExtDictStore::open(&ext_db_path(&dir.join("dict.db"))).unwrap();
        let id = ext.create_category("性能测试", None).unwrap();
        ext.insert_words(id, &synthetic_ext_words(N)).unwrap();
    }
    let t = std::time::Instant::now();
    let rep = do_rebuild(&dir).expect("重算应产出文件");
    let rebuild_ms = t.elapsed().as_secs_f64() * 1000.0;

    let t = std::time::Instant::now();
    let e = open_at(&dir);
    let open_ms = t.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(e.ext_dict_state(), ExtDictState::Active);
    assert!(
        rep.entries as usize > open_system_only(&dir).dict.entry_count(),
        "合并基底应比纯系统词库多"
    );
    eprintln!(
        "扩展词 {N} 条：重算 {rebuild_ms:.0}ms，启动（装载合并基底）{open_ms:.0}ms，基底词条 {}",
        rep.entries
    );
    assert!(
        open_ms < 2_000.0,
        "装载合并基底不该退化到秒级：{open_ms:.0}ms"
    );
    cleanup(&dir);
}

// ── Rime YAML 导入 ──

/// Rime 词典 YAML 样本：YAML 头 + # 注释 + 两列/三列词条 + 只有词没有读音的行。
const RIME_YAML_SAMPLE: &str = "# Rime dictionary\n# encoding: utf-8\n---\nname: test\nversion: \"2026-03-08\"\nsort: by_weight\n...\n##### 容错词\n凼塅壅\tdang di yong\n凼塅壅甲\tdang di yong jia\n寅卯辰\tyin mao chen\n关卡\tguan ka\t1000\n# 这是一条注释\n两个火\n三个生\n";

#[test]
fn test_ext_import_rime_yaml_skips_header_comments_and_word_only() {
    let dir = split_dir("rime_yaml");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("Rime样本").unwrap();

    // 预览：4 条可导入（凼塅壅/凼塅壅甲/寅卯辰/关卡），YAML 头、注释、只有词的行都不算。
    let preview = e.ext_import_preview(RIME_YAML_SAMPLE, Some(a)).unwrap();
    assert_eq!(preview.accepted, 4, "只有 4 行带读音的词条被接受");
    assert_eq!(preview.skipped, 0, "没有读音对不上的行");

    // 实际导入：三列行的权重记进 src_freq。
    let rep = e
        .ext_import(a, RIME_YAML_SAMPLE, Some("test.dict.yaml"))
        .unwrap();
    assert_eq!(rep.imported, 4);
    assert_eq!(rep.skipped, 0);
    let words = e.ext_words_page(a, None, 100, 0).unwrap();
    assert_eq!(words.len(), 4);
    let guanka = words.iter().find(|w| w.simplified == "关卡").unwrap();
    assert_eq!(guanka.src_freq, Some(1000), "三列行的权重原样记下");
    assert!(words
        .iter()
        .any(|w| w.simplified == "凼塅壅甲" && w.pinyin == "dang di yong jia"));
    // 只有词没有读音的行（两个火/三个生）不入库。
    assert!(!words
        .iter()
        .any(|w| w.simplified == "两个火" || w.simplified == "三个生"));
    cleanup(&dir);
}

#[test]
fn test_ext_import_plain_tsv_still_works_after_yaml_support() {
    let dir = split_dir("tsv_after_yaml");
    let mut e = open_at(&dir);
    let a = e.ext_category_create("纯TSV").unwrap();
    // 带表头的纯 TSV 不受 YAML 支持影响。
    let tsv = "词语\tpinyin\t频率\n凼塅壅\tdang di yong\t5\n寅卯辰\tyin mao chen\n";
    let rep = e.ext_import(a, tsv, None).unwrap();
    assert_eq!(rep.imported, 2);
    assert_eq!(rep.skipped, 0);
    cleanup(&dir);
}
