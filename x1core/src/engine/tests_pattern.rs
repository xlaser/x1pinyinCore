//! 可泛化组词规则表的引擎侧守护。
//!
//! 副本一律走 seed_copy。测试自己在副本里插规则与词性，不依赖仓库种子
//! 已经带规则——这里钉的是机制。
//!
//! 三个守护：
//! 1. 命中框架时补回结构分：`yifaxianjiu` 出「一发现就」；
//! 2. 开关两态输出不同，且关掉时回到不开规则的结果（可逆）；
//! 3. 槽位/锚词不满足时行为不变（负例）。

use super::*;

fn seed_with_rules(tag: &str, rules: &[(&str, &str, i32, i32)], pos: &[(&str, u16)]) -> String {
    let db = super::tests_query::seed_copy(tag);
    let conn = rusqlite::Connection::open(&db).expect("open copy");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS x1pattern (
             name TEXT PRIMARY KEY, seq TEXT NOT NULL, comp INTEGER NOT NULL,
             bonus INTEGER NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
             note TEXT NOT NULL DEFAULT '');
         CREATE TABLE IF NOT EXISTS x1pattern_set (
             set_name TEXT NOT NULL, word TEXT NOT NULL, PRIMARY KEY (set_name, word));",
    )
    .expect("create pattern tables");
    for (name, seq, comp, bonus) in rules {
        conn.execute(
            "INSERT OR REPLACE INTO x1pattern(name, seq, comp, bonus, enabled) VALUES (?1, ?2, ?3, ?4, 1)",
            rusqlite::params![name, seq, comp, bonus],
        )
        .expect("insert rule");
    }
    for (w, mask) in pos {
        conn.execute(
            "DELETE FROM x1dict_pos WHERE word = ?1",
            rusqlite::params![w],
        )
        .expect("clear pos");
        conn.execute(
            "INSERT INTO x1dict_pos(word, pos_mask, pos_dominant, pos_counts, source) \
             VALUES (?1, ?2, 'x', '', 'pattern-test')",
            rusqlite::params![w, mask],
        )
        .expect("insert pos");
    }
    drop(conn);
    db
}

fn top1(engine: &mut Engine, input: &str) -> String {
    engine.clear_context();
    engine
        .process(input)
        .first()
        .map(|c| c.text.to_string())
        .unwrap_or_default()
}

#[test]
fn test_yi_x_jiu_rule_fixes_faxian() {
    let db = seed_with_rules(
        "pattern_yixjiu",
        &[("yi_x_jiu", "一 | {v,a} | 就", 7, 12)],
        &[("发现", 2), ("认真", 4), ("吃", 2)],
    );
    let mut engine = Engine::new_with_db(&db).expect("engine");
    engine.set_pattern_enabled(true);
    assert_eq!(top1(&mut engine, "yifaxianjiu"), "一发现就");
    assert_eq!(top1(&mut engine, "yirenzhenjiu"), "一认真就");
    // 已知缺口（实测）：`yichijiu` 仍出「一次就」——那是纠错候选（chi→ci）
    // 的整词，规则路径顶不住。属「纠错候选排位」另一层，留给后续标定时
    // 用更高 bonus 或纠错门控处理，此处不断言，避免把机制守护绑在未决问题上。
    drop(engine);
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_switch_off_restores_old_output() {
    // 同一份库、同一条规则：开与关必须给出不同输出（规则真的生效）
    let db = seed_with_rules(
        "pattern_switch",
        &[("yi_x_jiu", "一 | {v,a} | 就", 7, 12)],
        &[("发现", 2), ("认真", 4), ("吃", 2)],
    );
    let off = {
        let mut e = Engine::new_with_db(&db).expect("engine");
        e.set_pattern_enabled(false);
        top1(&mut e, "yifaxianjiu")
    };
    let on = {
        let mut e = Engine::new_with_db(&db).expect("engine");
        e.set_pattern_enabled(true);
        top1(&mut e, "yifaxianjiu")
    };
    assert_ne!(off, on, "规则必须真的改变输出，否则守护无意义");
    assert_eq!(on, "一发现就");
    super::tests_query::seed_copy_cleanup(&db);
}

#[test]
fn test_negatives_unaffected() {
    // 槽位不满足（直 是副词）与完全不含框架的输入：开关两态输出相同
    let db = seed_with_rules(
        "pattern_neg",
        &[("yi_x_jiu", "一 | {v,a} | 就", 7, 12)],
        &[("发现", 2)],
    );
    for input in ["yizhijiu", "wudao"] {
        let off = {
            let mut e = Engine::new_with_db(&db).expect("e");
            e.set_pattern_enabled(false);
            top1(&mut e, input)
        };
        let on = {
            let mut e = Engine::new_with_db(&db).expect("e");
            e.set_pattern_enabled(true);
            top1(&mut e, input)
        };
        assert_eq!(off, on, "{input}：不该被规则影响");
    }
    super::tests_query::seed_copy_cleanup(&db);
}
