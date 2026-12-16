//! 扩展词库存储层测试（extdict.db）。每个测试在 test-tmp 下新建自己的库，
//! 不碰仓库里的种子库。

use crate::storage::ext_dict::{ext_db_path, ExtDictStore};
use std::path::{Path, PathBuf};

/// 本测试专用的 `extdict.db` 路径（目录带 pid，不同测试用 `tag` 区分）。
fn temp_path(tag: &str) -> PathBuf {
    let dir = crate::test_tmp::dir().join(format!("x1_extdict_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("extdict.db")
}

#[test]
fn test_ext_db_path_is_beside_dict_db() {
    let p = ext_db_path(Path::new("/tmp/x/dict.db"));
    assert_eq!(p, PathBuf::from("/tmp/x/extdict.db"));
}

#[test]
fn test_open_existing_returns_none_when_file_missing() {
    let p = temp_path("missing");
    assert!(ExtDictStore::open_existing(&p).unwrap().is_none());
    assert!(!p.exists(), "open_existing 不得建文件");
}

#[test]
fn test_open_creates_schema_and_version() {
    let p = temp_path("schema");
    {
        let s = ExtDictStore::open(&p).unwrap();
        assert!(s.categories().unwrap().is_empty());
        let v: String = s
            .raw_query("SELECT value FROM ext_meta WHERE key = 'schema_version'")
            .unwrap();
        assert_eq!(v, "1");
    }
    // 再开一次是幂等的
    let s = ExtDictStore::open(&p).unwrap();
    assert!(s.categories().unwrap().is_empty());
}

#[test]
fn test_category_crud_and_version() {
    let p = temp_path("cat");
    let mut s = ExtDictStore::open(&p).unwrap();

    let a = s.create_category("古诗词", None).unwrap();
    let b = s.create_category("医学", None).unwrap();
    assert!(b > a, "id 自增");
    assert_eq!(s.categories().unwrap().len(), 2);
    assert_eq!(s.category(a).unwrap().unwrap().name, "古诗词");
    assert_eq!(s.category(a).unwrap().unwrap().version, 1);

    // 改名不动 version；开关不动 version；两者都不改 id
    s.rename_category(a, "诗词").unwrap();
    assert_eq!(s.category(a).unwrap().unwrap().name, "诗词");
    assert_eq!(
        s.category(a).unwrap().unwrap().version,
        1,
        "改名不改 version"
    );
    s.set_category_enabled(a, false).unwrap();
    assert!(!s.category(a).unwrap().unwrap().enabled);
    assert_eq!(
        s.category(a).unwrap().unwrap().version,
        1,
        "开关不改 version"
    );

    // 自动分类按种类唯一：同一种类再建返回已存在的那一个
    let e1 = s
        .create_category("从用户词库挪出的词", Some("evicted"))
        .unwrap();
    let e2 = s.create_category("随便叫什么", Some("evicted")).unwrap();
    assert_eq!(e1, e2, "同种自动分类只能有一个");
    assert_eq!(s.find_auto("evicted").unwrap().unwrap().id, e1);
    assert!(s.find_auto("migrated").unwrap().is_none());

    s.delete_category(b).unwrap();
    assert!(s.category(b).unwrap().is_none(), "删除后查不到");
    assert!(s.delete_category(b).is_err(), "删不存在的分类报错");
}

#[test]
fn test_words_insert_page_delete_and_version() {
    let p = temp_path("words");
    let mut s = ExtDictStore::open(&p).unwrap();
    let c = s.create_category("测试", None).unwrap();

    let n = s
        .insert_words(
            c,
            &[
                ("甲乙".to_string(), "jia yi".to_string(), Some(500)),
                ("丙丁".to_string(), "bing ding".to_string(), None),
                ("甲乙".to_string(), "jia yi".to_string(), Some(900)),
            ],
        )
        .unwrap();
    assert_eq!(n, 2, "同分类内 (词, 读音) 唯一，重复行不插入");
    assert_eq!(s.word_count(c).unwrap(), 2);
    assert_eq!(
        s.category(c).unwrap().unwrap().version,
        2,
        "写入一次自增一次"
    );
    assert_eq!(
        s.category(c).unwrap().unwrap().word_count,
        2,
        "分类上的冗余计数跟着变"
    );

    // 频率保留先导入的那次的值（重复导入幂等）
    let first = s.words_page(c, None, 10, 0).unwrap().remove(0);
    assert_eq!(first.simplified, "甲乙");
    assert_eq!(first.src_freq, Some(500));

    // 分页按 id 升序；搜索匹配词或去空格的读音
    let page = s.words_page(c, None, 1, 1).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].simplified, "丙丁");
    assert_eq!(page[0].src_freq, None);
    assert_eq!(s.word_count_filtered(c, Some("bingding")).unwrap(), 1);
    assert_eq!(s.word_count_filtered(c, Some("甲")).unwrap(), 1);
    assert_eq!(s.words_page(c, Some("zzz"), 10, 0).unwrap().len(), 0);

    // 删词：版本自增、计数归零
    let n = s
        .delete_words(c, &[("甲乙".to_string(), "jia yi".to_string())])
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(s.word_count(c).unwrap(), 1);
    assert_eq!(s.category(c).unwrap().unwrap().version, 3);

    // 清空：词条全删、分类还在
    s.insert_words(c, &[("戊己".to_string(), "wu ji".to_string(), None)])
        .unwrap();
    s.clear_category(c).unwrap();
    assert_eq!(s.word_count(c).unwrap(), 0);
    assert!(s.category(c).unwrap().is_some());

    // 删分类连带删它的词（数字列转成文本再读：raw_query 只取文本）
    s.insert_words(c, &[("庚辛".to_string(), "geng xin".to_string(), None)])
        .unwrap();
    s.delete_category(c).unwrap();
    let left = s
        .raw_query("SELECT CAST(COUNT(*) AS TEXT) FROM ext_words")
        .unwrap();
    assert_eq!(left, "0");
}

#[test]
fn test_enabled_signature_order_and_filter() {
    let p = temp_path("sig");
    let mut s = ExtDictStore::open(&p).unwrap();
    let a = s.create_category("A", None).unwrap();
    let b = s.create_category("B", None).unwrap();
    s.insert_words(a, &[("一".to_string(), "yi".to_string(), None)])
        .unwrap();
    // 空分类不进签名：新建一个空分类不改变合并键，也就不触发重算
    assert_eq!(s.enabled_signature().unwrap(), vec![(a, 2)]);
    s.insert_words(b, &[("二".to_string(), "er".to_string(), None)])
        .unwrap();
    s.set_category_enabled(b, false).unwrap();
    // 只有打开着的分类进签名；version 是内容版本
    assert_eq!(s.enabled_signature().unwrap(), vec![(a, 2)]);
    s.set_category_enabled(b, true).unwrap();
    assert_eq!(s.enabled_signature().unwrap(), vec![(a, 2), (b, 2)]);
}

#[test]
fn test_readonly_open_does_not_create_file() {
    let p = temp_path("ro");
    assert!(
        ExtDictStore::open_readonly(&p).is_err(),
        "文件不存在时只读打开失败"
    );
    assert!(!p.exists());
    {
        let mut s = ExtDictStore::open(&p).unwrap();
        let c = s.create_category("只读", None).unwrap();
        s.insert_words(c, &[("子丑".to_string(), "zi chou".to_string(), Some(7))])
            .unwrap();
    }
    let ro = ExtDictStore::open_readonly(&p).unwrap();
    assert_eq!(ro.categories().unwrap().len(), 1);
}

#[test]
fn test_newer_schema_version_is_rejected() {
    let p = temp_path("ver");
    {
        let mut s = ExtDictStore::open(&p).unwrap();
        s.raw_execute("UPDATE ext_meta SET value = '99' WHERE key = 'schema_version'")
            .unwrap();
    }
    let err = ExtDictStore::open(&p)
        .err()
        .expect("比程序新的版本必须拒绝打开");
    assert!(
        err.to_string().contains("99"),
        "错误信息要带上文件里的版本号: {err}"
    );
}

#[test]
fn test_filter_count_matches_paged_total() {
    let p = temp_path("filter");
    let mut s = ExtDictStore::open(&p).unwrap();
    let c = s.create_category("搜索", None).unwrap();

    // 25 条，每页 5 条，够翻好几页。偶数条是「新闻N / xin wen」，奇数条是「报纸N / bao zhi」：
    // 下面两组过滤词各命中其中一组，互不命中。
    let mut words = Vec::new();
    for i in 0..25 {
        let (text, pinyin) = if i % 2 == 0 {
            (format!("新闻{i}"), "xin wen".to_string())
        } else {
            (format!("报纸{i}"), "bao zhi".to_string())
        };
        words.push((text, pinyin, None));
    }
    assert_eq!(s.insert_words(c, &words).unwrap(), 25);

    // 同一个过滤词下，算出来的总数要等于一页页翻完数出来的条数，并且确实搜得到。
    // 「新闻」命中的是词本身；「xinwen」在带空格的读音里找不到，命中的是去掉空格的读音。
    for (filter, want) in [("新闻", 13), ("xinwen", 13), ("报纸", 12), ("baozhi", 12)] {
        let total = s.word_count_filtered(c, Some(filter)).unwrap();
        assert_eq!(total, want, "过滤词 {filter} 命中的总数");
        let mut got = Vec::new();
        let mut offset = 0;
        loop {
            let page = s.words_page(c, Some(filter), 5, offset).unwrap();
            if page.is_empty() {
                break;
            }
            got.extend(page);
            offset += 5;
        }
        assert_eq!(
            got.len() as i64,
            total,
            "过滤词 {filter}：翻完所有页的条数要等于总数"
        );
        assert!(
            got.windows(2).all(|w| w[0].id < w[1].id),
            "过滤词 {filter}：翻页不重不漏"
        );
        for w in &got {
            let hit = w.simplified.contains(filter) || w.pinyin.replace(' ', "").contains(filter);
            assert!(
                hit,
                "搜出来的每一条都要满足过滤词 {filter}：{}",
                w.simplified
            );
        }
    }

    // 空白过滤串等于不过滤：计数是全部词条数，分页也不滤掉任何词
    for blank in ["", "   "] {
        assert_eq!(
            s.word_count_filtered(c, Some(blank)).unwrap(),
            25,
            "空白过滤串 {blank:?}"
        );
        let page = s.words_page(c, Some(blank), 10, 0).unwrap();
        assert_eq!(page.len(), 10, "空白过滤串 {blank:?} 不该把词条滤掉");
    }
}

#[test]
fn test_insert_words_into_missing_category_rolls_back() {
    let p = temp_path("rollback");
    let mut s = ExtDictStore::open(&p).unwrap();
    let real = s.create_category("真分类", None).unwrap();
    s.insert_words(real, &[("甲".to_string(), "jia".to_string(), Some(3))])
        .unwrap();
    let ghost = real + 1000;
    assert!(s.category(ghost).unwrap().is_none(), "前提：这个分类不存在");

    let batch = [
        ("孤儿一".to_string(), "gu ling yi".to_string(), None),
        ("孤儿二".to_string(), "gu ling er".to_string(), Some(9)),
    ];
    assert!(
        s.insert_words(ghost, &batch).is_err(),
        "写进不存在的分类要报错"
    );

    // 整批回滚：这一批一条都不剩；别的分类的词、版本、计数都没动
    let left = s
        .raw_query("SELECT CAST(COUNT(*) AS TEXT) FROM ext_words")
        .unwrap();
    assert_eq!(left, "1", "只留下真分类原有的那一条");
    let orphan = s
        .raw_query(&format!(
            "SELECT CAST(COUNT(*) AS TEXT) FROM ext_words WHERE category_id = {ghost}"
        ))
        .unwrap();
    assert_eq!(orphan, "0", "不存在的分类下不留孤儿词条");
    let real_cat = s.category(real).unwrap().unwrap();
    assert_eq!(real_cat.version, 2, "真分类的 version 不受影响");
    assert_eq!(real_cat.word_count, 1);
    assert_eq!(
        s.enabled_signature().unwrap(),
        vec![(real, 2)],
        "合并键的输入不受影响"
    );

    // 回滚之后连接没有留在事务里：正常写入照旧可用
    assert_eq!(
        s.insert_words(real, &[("乙".to_string(), "yi".to_string(), None)])
            .unwrap(),
        1
    );
    assert_eq!(s.category(real).unwrap().unwrap().version, 3);
}

mod merged_file {
    use super::*;
    use crate::dict::Dict;
    use crate::storage::ext_cache::{
        cleanup_stale, merged_key, merged_path, parse_header, EXT_HEADER_LEN, EXT_MAGIC,
    };
    use crate::storage::ext_cache::{expected_key, rebuild};
    use crate::storage::{Storage, X1DictWord};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            crate::test_tmp::dir().join(format!("x1_extcache_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn small_dict() -> Dict {
        let mut d = Dict::new();
        d.insert("ni hao", "你好", 5000, true);
        d.insert("ce shi", "测试", 800, true);
        d.shrink_to_fit();
        d.finish_load();
        d
    }

    #[test]
    fn test_merged_key_depends_on_every_part() {
        let base = merged_key("0123456789abcdef", 3, 100, &[(1, 2), (5, 1)]);
        assert_eq!(base.len(), 32);
        assert!(base.chars().all(|c| c.is_ascii_hexdigit()));
        // 同输入同键
        assert_eq!(
            base,
            merged_key("0123456789abcdef", 3, 100, &[(1, 2), (5, 1)])
        );
        // 四个组成部分任一变化，键就变
        assert_ne!(
            base,
            merged_key("fedcba9876543210", 3, 100, &[(1, 2), (5, 1)]),
            "系统词库哈希"
        );
        assert_ne!(
            base,
            merged_key("0123456789abcdef", 4, 100, &[(1, 2), (5, 1)]),
            "编辑版本"
        );
        assert_ne!(
            base,
            merged_key("0123456789abcdef", 3, 101, &[(1, 2), (5, 1)]),
            "行数"
        );
        assert_ne!(
            base,
            merged_key("0123456789abcdef", 3, 100, &[(1, 2)]),
            "少一个分类 = 关闭了它"
        );
        assert_ne!(
            base,
            merged_key("0123456789abcdef", 3, 100, &[(1, 3), (5, 1)]),
            "分类内容变了"
        );
    }

    #[test]
    fn test_merged_path_uses_first_eight_of_key() {
        let key = merged_key("0123456789abcdef", 3, 100, &[]);
        let p = merged_path(Path::new("/d"), &key);
        assert_eq!(
            p,
            PathBuf::from(format!("/d/dict.ext_arena_cache.{}.bin", &key[..8]))
        );
    }

    #[test]
    fn test_save_then_load_roundtrip_and_query_equivalence() {
        let dir = temp_dir("roundtrip");
        let d = small_dict();
        let key = merged_key("0123456789abcdef", 3, 100, &[(1, 2)]);
        let path = crate::storage::ext_cache::save_merged(&dir, &key, 2, &d).expect("写入成功");
        assert_eq!(path, merged_path(&dir, &key));

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], EXT_MAGIC, "文件头魔数");
        let (entries, a, w, s) = parse_header(&bytes, &key).expect("键匹配时头能解析");
        assert_eq!(entries, 2);
        assert_eq!(
            EXT_HEADER_LEN + a + w + s,
            bytes.len(),
            "三段长度加起来正好是文件长"
        );
        assert!(
            parse_header(&bytes, &merged_key("0123456789abcdef", 4, 100, &[(1, 2)])).is_none(),
            "键不符拒绝"
        );
        assert!(
            parse_header(&bytes[..bytes.len() - 1], &key).is_none(),
            "截断拒绝"
        );
        assert!(
            parse_header(&bytes[..EXT_HEADER_LEN], &key).is_none(),
            "只剩文件头拒绝"
        );

        let (arena, wi, sc) = crate::storage::ext_cache::load_merged(&dir, &key).expect("装载");
        let loaded = Dict::from_cached(arena, wi, &sc).expect("还原成 Dict");
        let want: Vec<_> = d
            .query(&["ni", "hao"])
            .iter()
            .map(|c| (c.text.to_string(), c.base_freq))
            .collect();
        let got: Vec<_> = loaded
            .query(&["ni", "hao"])
            .iter()
            .map(|c| (c.text.to_string(), c.base_freq))
            .collect();
        assert_eq!(want, got, "装载回来的查询结果与写进去的一致");
        assert_eq!(loaded.find_freq("ce shi", "测试"), Some(800));
    }

    #[test]
    fn test_load_merged_rejects_missing_and_garbage() {
        let dir = temp_dir("reject");
        let key = merged_key("0123456789abcdef", 3, 100, &[(1, 2)]);
        assert!(
            crate::storage::ext_cache::load_merged(&dir, &key).is_none(),
            "文件不存在"
        );
        std::fs::write(merged_path(&dir, &key), b"garbage").unwrap();
        assert!(
            crate::storage::ext_cache::load_merged(&dir, &key).is_none(),
            "垃圾内容"
        );
    }

    #[test]
    fn test_cleanup_stale_keeps_only_current_key() {
        let dir = temp_dir("stale");
        let d = small_dict();
        let k1 = merged_key("0123456789abcdef", 3, 100, &[(1, 1)]);
        let k2 = merged_key("0123456789abcdef", 3, 100, &[(1, 2)]);
        crate::storage::ext_cache::save_merged(&dir, &k1, 2, &d).unwrap();
        crate::storage::ext_cache::save_merged(&dir, &k2, 2, &d).unwrap();
        // 无关文件不能被误删
        std::fs::write(dir.join("dict.arena_cache.bin"), b"keep").unwrap();
        std::fs::write(dir.join("dict.ext_arena_cache.zzzzzzzz.bin.tmp"), b"keep").unwrap();

        let removed = cleanup_stale(&dir, &k2);
        assert_eq!(removed, 1);
        assert!(!merged_path(&dir, &k1).exists(), "旧键的文件被清掉");
        assert!(merged_path(&dir, &k2).exists(), "当前键的文件保留");
        assert!(
            dir.join("dict.arena_cache.bin").exists(),
            "系统词库缓存不动"
        );
        assert!(
            dir.join("dict.ext_arena_cache.zzzzzzzz.bin.tmp").exists(),
            "没写完的临时文件不动（由写入方处理）"
        );
    }

    /// 建一个带缓存键的小系统词库（不碰仓库种子）。
    fn make_dict_db(dir: &Path, words: &[(&str, &str, i64)]) -> PathBuf {
        let p = dir.join("dict.db");
        let mut st = Storage::open(&p).unwrap();
        for (text, pinyin, freq) in words {
            st.add_x1dict_word(&X1DictWord {
                simplified: text.to_string(),
                pinyin: pinyin.to_string(),
                freq: *freq,
                is_primary: true,
            })
            .unwrap();
        }
        st.set_seed_meta("x1dict_sync_hash", "0123456789abcdef")
            .unwrap();
        p
    }

    fn insert(ext: &mut ExtDictStore, cat: i64, words: &[(&str, &str, Option<i64>)]) {
        ext.insert_words(
            cat,
            &words
                .iter()
                .map(|(t, p, f)| (t.to_string(), p.to_string(), *f))
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }

    #[test]
    fn test_rebuild_only_adds_missing_and_estimates_freq() {
        let dir = temp_dir("rebuild");
        let dict_db = make_dict_db(&dir, &[("你好", "ni hao", 777), ("测试", "ce shi", 300)]);
        let ext_db = dir.join("extdict.db");
        {
            let mut ext = ExtDictStore::open(&ext_db).unwrap();
            let a = ext.create_category("甲", None).unwrap();
            let b = ext.create_category("乙", None).unwrap();
            // 甲：一个系统词库已有的词（必须跳过）、一个新词
            insert(
                &mut ext,
                a,
                &[
                    ("你好", "ni hao", Some(999_999)),
                    ("甲乙丙", "jia yi bing", Some(5)),
                ],
            );
            // 乙：和甲重复的新词（先导入的甲优先）+ 自己的新词（没有频率）
            insert(
                &mut ext,
                b,
                &[
                    ("甲乙丙", "jia yi bing", Some(9)),
                    ("丁戊", "ding wu", None),
                ],
            );
            // 丙：关闭着的分类不参与
            let c = ext.create_category("丙", None).unwrap();
            insert(&mut ext, c, &[("己庚", "ji geng", None)]);
            ext.set_category_enabled(c, false).unwrap();
        }

        let rep = rebuild(&dict_db, &ext_db)
            .unwrap()
            .expect("有打开的分类就要产出");
        // 系统词 2 + 生效的新词 2；跳过 2（系统词库已有的「你好」、乙里重复的「甲乙丙」）
        assert_eq!(rep.entries, 4);
        assert_eq!(rep.skipped, 2);
        assert!(rep.path.exists());
        assert_eq!(rep.key.len(), 32);

        let (arena, wi, sc) = crate::storage::ext_cache::load_merged(&dir, &rep.key).unwrap();
        let d = Dict::from_cached(arena, wi, &sc).unwrap();
        assert_eq!(
            d.find_freq("ni hao", "你好"),
            Some(777),
            "系统词库里已有的词，词频一律不动"
        );
        assert_eq!(
            d.find_freq("jia yi bing", "甲乙丙"),
            Some(crate::char_freq::compute_freq("甲乙丙").max(1)),
            "新词频率按字频估，不采用文件里的频率"
        );
        assert_eq!(
            d.find_freq("ding wu", "丁戊"),
            Some(crate::char_freq::compute_freq("丁戊").max(1))
        );
        assert!(
            d.find_freq("ji geng", "己庚").is_none(),
            "关闭着的分类不进合并基底"
        );
    }

    #[test]
    fn test_rebuild_returns_none_when_nothing_to_merge() {
        let dir = temp_dir("rebuild_none");
        let dict_db = make_dict_db(&dir, &[("你好", "ni hao", 777)]);
        let ext_db = dir.join("extdict.db");
        // 没有 extdict.db
        assert!(rebuild(&dict_db, &ext_db).unwrap().is_none());
        assert!(!ext_db.exists(), "无可合并时不建扩展词库文件");
        // 有库、没有分类
        drop(ExtDictStore::open(&ext_db).unwrap());
        assert!(rebuild(&dict_db, &ext_db).unwrap().is_none());
        // 分类都关着
        let a;
        {
            let mut ext = ExtDictStore::open(&ext_db).unwrap();
            a = ext.create_category("甲", None).unwrap();
            insert(&mut ext, a, &[("子丑", "zi chou", None)]);
            ext.set_category_enabled(a, false).unwrap();
        }
        assert!(rebuild(&dict_db, &ext_db).unwrap().is_none());
        // 系统词库没有缓存键（开发用的未标定库）→ 即使分类打开着也不参与
        Storage::open(&dict_db)
            .unwrap()
            .set_seed_meta("x1dict_sync_hash", "")
            .unwrap();
        ExtDictStore::open(&ext_db)
            .unwrap()
            .set_category_enabled(a, true)
            .unwrap();
        assert!(rebuild(&dict_db, &ext_db).unwrap().is_none());
    }

    #[test]
    fn test_expected_key_matches_rebuild_and_follows_changes() {
        let dir = temp_dir("expected");
        let dict_db = make_dict_db(&dir, &[("你好", "ni hao", 777)]);
        let ext_db = dir.join("extdict.db");
        let user_db = dir.join("user.db");
        let storage = Storage::open_split(&dict_db, &user_db).unwrap();

        assert!(
            expected_key(&storage).is_none(),
            "没有扩展词库 → 没有期望键"
        );
        let mut ext = ExtDictStore::open(&ext_db).unwrap();
        let a = ext.create_category("甲", None).unwrap();
        insert(&mut ext, a, &[("子丑", "zi chou", None)]);
        let key = expected_key(&storage).expect("有打开的分类就有期望键");
        let rep = rebuild(&dict_db, &ext_db).unwrap().unwrap();
        assert_eq!(rep.key, key, "rebuild 产出的键必须等于引擎期望的键");

        // 分类内容变了 → 期望键跟着变
        insert(&mut ext, a, &[("寅卯", "yin mao", None)]);
        assert_ne!(expected_key(&storage), Some(key));
        // 关掉它 → 没有期望键
        ext.set_category_enabled(a, false).unwrap();
        assert!(expected_key(&storage).is_none());
    }

    #[test]
    fn test_expected_key_none_in_merged_layout() {
        let dir = temp_dir("expected_merged");
        let dict_db = make_dict_db(&dir, &[("你好", "ni hao", 777)]);
        let ext_db = ext_db_path(&dict_db);
        {
            let mut ext = ExtDictStore::open(&ext_db).unwrap();
            let a = ext.create_category("甲", None).unwrap();
            insert(&mut ext, a, &[("子丑", "zi chou", None)]);
        }
        let storage = Storage::open(&dict_db).unwrap(); // 合并布局（单库）
        assert!(!storage.is_split());
        assert!(expected_key(&storage).is_none(), "合并布局下扩展词库不生效");
    }
}
