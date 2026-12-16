//! 行为回放评测。
//!
//! 把用户的真实打字记录（selections.jsonl，每条 = 一次候选提交：input + 用户选了
//! 第几个 + picked_text）逐条**重放**给当前引擎，回答一个问题：
//! 「用户当时选的词，现在的引擎能不能直接排第一？」
//!
//! 与 eval_baseline（150 句固定语料）的区别：固定语料测的是算法冷启动质量，
//! 行为回放测的是**真实使用中的引擎表现**——调行为类旋钮（绿词采纳门槛、
//! freq_ratio 误选守卫等）应以本工具的指标为准，固定语料测不出这些。
//!
//! v2 噪音过滤：真实日志混有 ~6% 非意图事件（选错→删除重打的
//! 中间态、教学连击、天马行空白造词）。过滤器三原则：
//! ① 只标记**高置信噪音**（只有一种合理解释的模式，宁可漏杀不可错杀）；
//! ② **标记分段而非删除**——全集/干净集/噪音集三栏并列，过滤改变可见；
//! ③ **复核清单全量落盘**——被标记事件逐条列出供人工否决。
//! 承认的残留误差：打了错字但没纠正的事件在数据里不可见，无法过滤；
//! 天马行空类无法可靠自动判定，不过滤。
//!
//! 运行：
//! ```sh
//! cargo test -p x1core --release eval_replay -- --nocapture
//! ```
//! 环境变量：
//! - `X1_REPLAY_LOG`：selections.jsonl 路径（默认当前数据目录下的——按指针解析，
//!   macOS 默认 ~/Library/Application Support/x1pinyin，Windows 默认 %APPDATA%\x1pinyin）
//! - `X1_REPLAY_DB`：**单库**模式的回放 DB。只有这一个文件里的表 + 上文，
//!   **不带用户学习数据**（mac 双库布局下学习数据在 user.db）。没给时取数据目录里的
//!   dict.db（旧布局 x1pinyin.db），再没有取仓库种子。
//! - `X1_REPLAY_SPLIT=1`：**双库**模式——系统词库 + 用户库，带用户的学习数据（学过的词、
//!   输入映射、黑名单）。库用 `X1_REPLAY_DICT_DB` + `X1_REPLAY_USER_DB` 指定，没给的那个
//!   取数据目录里的同名文件。与 `X1_REPLAY_DB` 互斥；配置自相矛盾或定位不到就直接报错退出，
//!   **不回落成另一种模式**——两种口径的数字不能混着比。
//! - 无论哪种模式，一律先复制副本（连同 `-wal` / `-shm`）到 test-tmp 再打开，绝不直接
//!   打开活动 DB 或仓库种子。**A/B 对比必须显式固定库**，否则活动 DB 漂移会造成假差异。
//! - `X1_REPLAY_CHAIN`：1（默认）= 链式回放（按 ts 顺序，把前序 picked_text 推进
//!   context，5 分钟间隔算新会话）；0 = 每条独立冷上下文
//!
//! 已知保真边界（v1 不处理）：日志的 context 字段恒为空（Swift 侧未记录）→ 上下文
//! 靠链式重建（真实打字的近似）；引擎用默认 fuzzy/correction 配置（与用户偏好
//! 可能有出入）；日志里混有极少数非拼音 input（符号提交等）会进 absent 统计。
//! 测量工具不 assert 阈值（同 eval_baseline），JSON 落盘系统临时目录
//! x1_eval_replay.json（跨平台：std::env::temp_dir()）。

#[cfg(test)]
mod tests {
    use crate::engine::Engine;

    /// 一个库文件的出处。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Origin {
        /// 环境变量里显式给的路径。
        Explicit,
        /// 当前数据目录（按指针解析）里的同名文件。
        DataDir,
        /// 仓库种子（`x1core/assets/x1pinyin.db`）。
        RepoSeed,
    }

    /// 回放的数据源。两种模式口径不同，输出里必须写明用的是哪种——
    /// 两种的数字不能混着比。
    #[derive(Debug, Clone, PartialEq)]
    enum Source {
        /// 单库：只有这一个文件里的表 + 上文，**不带用户学习数据**。
        Single(Origin),
        /// 双库：系统词库 + 用户库，带用户的学习数据（学过的词、输入映射、黑名单）。
        Split { dict: Origin, user: Origin },
    }

    /// 环境变量怎么决定数据源（纯函数，可单测）。`lookup` 读环境变量，`data_dir` 是当前
    /// 数据目录（定位不到传 `None`）。`Err` 的内容是给使用者看的说明——配置自相矛盾或
    /// 定位不到目录时直接报错，不回落成另一种模式。
    fn decide_source(
        lookup: &dyn Fn(&str) -> Option<String>,
        data_dir: Option<&std::path::Path>,
    ) -> Result<Source, String> {
        let split = lookup("X1_REPLAY_SPLIT").is_some_and(|v| v != "0");
        let db = lookup("X1_REPLAY_DB");
        let dict = lookup("X1_REPLAY_DICT_DB");
        let user = lookup("X1_REPLAY_USER_DB");
        if !split {
            if dict.is_some() || user.is_some() {
                return Err(
                    "给了 X1_REPLAY_DICT_DB / X1_REPLAY_USER_DB 却没设 X1_REPLAY_SPLIT=1。\n\
                     要带用户学习数据：两个库都给（或都不给、取数据目录里的）并设 \
                     X1_REPLAY_SPLIT=1；只跑单库：改用 X1_REPLAY_DB。"
                        .into(),
                );
            }
            if db.is_some() {
                return Ok(Source::Single(Origin::Explicit));
            }
            // 默认：数据目录里的 dict.db（旧布局 x1pinyin.db）→ 仓库种子
            let in_data_dir = data_dir
                .is_some_and(|d| d.join("dict.db").is_file() || d.join("x1pinyin.db").is_file());
            return Ok(Source::Single(if in_data_dir {
                Origin::DataDir
            } else {
                Origin::RepoSeed
            }));
        }
        if db.is_some() {
            return Err(
                "X1_REPLAY_SPLIT=1 与 X1_REPLAY_DB 不能同时给：单库和双库是两种口径。".into(),
            );
        }
        if (dict.is_none() || user.is_none()) && data_dir.is_none() {
            return Err(format!(
                "X1_REPLAY_SPLIT=1 需要数据目录里的 dict.db / user.db，但定位不到数据目录（环境变量 \
                 {} 缺失）。请显式给 X1_REPLAY_DICT_DB 和 X1_REPLAY_USER_DB。",
                crate::data_dir::missing_env_name()
            ));
        }
        let origin = |given: &Option<String>| {
            if given.is_some() {
                Origin::Explicit
            } else {
                Origin::DataDir
            }
        };
        Ok(Source::Split {
            dict: origin(&dict),
            user: origin(&user),
        })
    }

    /// 复制一个库文件及其 `-wal` / `-shm` 伴生文件（活库是 WAL 模式，最近的学习可能还在
    /// WAL 里；只拷主文件会读不到）。只读源文件，目标先清掉旧的。
    fn copy_db_set(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
        for suffix in ["", "-wal", "-shm"] {
            let s = std::path::PathBuf::from(format!("{}{}", src.display(), suffix));
            if !suffix.is_empty() && !s.exists() {
                let _ = std::fs::remove_file(format!("{}{}", dst.display(), suffix));
                continue;
            }
            let d = std::path::PathBuf::from(format!("{}{}", dst.display(), suffix));
            let _ = std::fs::remove_file(&d);
            std::fs::copy(&s, &d).map_err(|e| format!("复制 {} 失败: {e}", s.display()))?;
        }
        Ok(())
    }

    /// 复制好、可以打开的副本。
    struct Prepared {
        dict: std::path::PathBuf,
        /// 双库模式才有。
        user: Option<std::path::PathBuf>,
        /// 给输出用的一句话：模式 + 每个库的出处。
        describe: String,
    }

    /// 某个出处对应的源文件路径（双库模式下每个库的文件名固定）。
    fn origin_path(
        origin: Origin,
        explicit: Option<&String>,
        data_dir: Option<&std::path::Path>,
        file_name: &str,
    ) -> Result<std::path::PathBuf, String> {
        match origin {
            Origin::Explicit => Ok(explicit.map(std::path::PathBuf::from).unwrap_or_default()),
            Origin::DataDir => Ok(data_dir.ok_or("定位不到数据目录")?.join(file_name)),
            Origin::RepoSeed => Ok(std::path::PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/x1pinyin.db"
            ))),
        }
    }

    /// 把数据源复制成副本（落在 `tmp` 下，一律不直接打开源文件）。`dir_note` 说明当前
    /// 数据目录是怎么定位到的（默认目录 / 指针指向的自定义目录）。
    ///
    /// 副本文件名是固定的：`tmp` 必须是「这一次运行独占」的目录。回放主流程传 test-tmp
    /// 根目录，测试各传自己的 `scratch_dir`——曾经测试和主流程共用根目录，并行时测试把
    /// 自己的小库盖到主流程的副本上，回放打开的是别人的库（首选命中 0.1%）。
    fn prepare(
        src: &Source,
        lookup: &dyn Fn(&str) -> Option<String>,
        data_dir: Option<&std::path::Path>,
        dir_note: &str,
        tmp: &std::path::Path,
    ) -> Result<Prepared, String> {
        match src {
            Source::Single(origin) => {
                // 数据目录里旧布局的 x1pinyin.db 优先于 dict.db
                let mut path = origin_path(*origin, lookup("X1_REPLAY_DB").as_ref(), data_dir, "")?;
                let mut note = match origin {
                    Origin::Explicit => "X1_REPLAY_DB".to_string(),
                    Origin::DataDir => "数据目录".to_string(),
                    Origin::RepoSeed => "仓库种子".to_string(),
                };
                if *origin == Origin::DataDir {
                    let legacy = data_dir.unwrap().join("x1pinyin.db");
                    path = if legacy.is_file() {
                        legacy
                    } else {
                        data_dir.unwrap().join("dict.db")
                    };
                    note = format!(
                        "数据目录里的 {}（{}）",
                        path.file_name().unwrap().to_string_lossy(),
                        dir_note
                    );
                }
                let dst = tmp.join("x1_replay_db_copy.db");
                copy_db_set(&path, &dst)?;
                Ok(Prepared {
                    dict: dst,
                    user: None,
                    describe: format!("单库（{note}；不带用户学习数据）"),
                })
            }
            Source::Split { dict, user } => {
                let dict_src = origin_path(
                    *dict,
                    lookup("X1_REPLAY_DICT_DB").as_ref(),
                    data_dir,
                    "dict.db",
                )?;
                let user_src = origin_path(
                    *user,
                    lookup("X1_REPLAY_USER_DB").as_ref(),
                    data_dir,
                    "user.db",
                )?;
                if !dict_src.is_file() {
                    return Err(format!("系统词库不存在: {}", dict_src.display()));
                }
                if !user_src.is_file() {
                    return Err(format!("用户库不存在: {}", user_src.display()));
                }
                let d_dst = tmp.join("x1_replay_dict_copy.db");
                let u_dst = tmp.join("x1_replay_user_copy.db");
                copy_db_set(&dict_src, &d_dst)?;
                copy_db_set(&user_src, &u_dst)?;
                let say = |o: Origin| match o {
                    Origin::Explicit => "显式路径".to_string(),
                    Origin::DataDir => format!("数据目录（{dir_note}）"),
                    Origin::RepoSeed => unreachable!("双库模式的库不用仓库种子"),
                };
                Ok(Prepared {
                    dict: d_dst,
                    user: Some(u_dst),
                    describe: format!(
                        "双库（词库：{}；用户库：{}；带用户学习数据）",
                        say(*dict),
                        say(*user)
                    ),
                })
            }
        }
    }

    /// 按副本打开回放引擎：双库走 `open_split`，单库走 `new_with_db`。
    fn open_replay_engine(p: &Prepared) -> Result<Engine, String> {
        let dict = p.dict.to_string_lossy().into_owned();
        match &p.user {
            Some(user) => {
                Engine::open_split(&dict, &user.to_string_lossy()).map_err(|e| format!("{e:?}"))
            }
            None => Engine::new_with_db(&dict).map_err(|e| format!("{e:?}")),
        }
    }

    /// 回放 JSON 输出路径（系统临时目录；评测运行器读同一路径）。
    fn eval_json_path() -> std::path::PathBuf {
        std::env::temp_dir().join("x1_eval_replay.json")
    }

    /// 一条选择记录（只取回放需要的 4 个字段；candidates/features 不解析——
    /// 回放重新跑 process，当时展示的候选列表只用于参考不用于判定）。
    #[derive(Debug, Clone)]
    struct ReplayEvent {
        ts: i64,
        input: String,
        picked: usize,
        picked_text: String,
    }

    /// 噪音标记类型（复核清单用）。
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum NoiseFlag {
        /// 纠正序列：同 input 连续（中间无其他输入）、间隔 ≤120s、picked_text 不同
        /// → 除最后一条（最终意图）外全是非意图中间态（选错→删除→重打）。
        CorrectionSeq,
        /// 教学连击：同 (input, picked_text) 背靠背 ≥3 次、间隔 ≤60s
        /// → 第一条保留（真实意图），其余是刻意重复（教学/测试）。
        TeachingBurst,
    }

    impl NoiseFlag {
        fn label(&self) -> &'static str {
            match self {
                NoiseFlag::CorrectionSeq => "纠正序列",
                NoiseFlag::TeachingBurst => "教学连击",
            }
        }
    }

    /// 高置信噪音标记（推断式，防线一：只标记只有一种合理解释的模式）。
    ///
    /// 两种模式的判定依据：
    /// - 纠正序列：人不可能在同一时刻对同一输入想要两个不同的词——同 input
    ///   连续事件换了词，前面那条必非最终意图（错选/改主意）。保留最后一条。
    /// - 教学连击：正常打字不会瞬间背靠背重复同一个词——只有刻意重复。
    ///   保留第一条（首次选择是真实意图），其余标记。
    ///
    /// 刻意不做的：天马行空白造词无法可靠自动判定（长句自造大多是真实意图），
    /// 不过滤；打了错字但没纠正在数据里不可见，是承认的残留误差。
    ///
    /// 返回 (事件下标, 标记)，按下标排序去重。
    fn flag_noise(events: &[ReplayEvent]) -> Vec<(usize, NoiseFlag)> {
        let n = events.len();
        let mut flags: Vec<(usize, NoiseFlag)> = Vec::new();

        // 纠正序列：同 input 连续分组（间隔 ≤120s），组内 picked_text 不同
        // → 除最后一条外全部标记
        let mut i = 0;
        while i < n {
            let mut j = i + 1;
            while j < n
                && events[j].input == events[i].input
                && events[j].ts - events[j - 1].ts <= 120
            {
                j += 1;
            }
            if j - i > 1 {
                let distinct: std::collections::HashSet<&str> = events[i..j]
                    .iter()
                    .map(|e| e.picked_text.as_str())
                    .collect();
                if distinct.len() > 1 {
                    for k in i..j - 1 {
                        flags.push((k, NoiseFlag::CorrectionSeq));
                    }
                }
            }
            i = j;
        }

        // 教学连击：同 (input, picked_text) 背靠背 ≥3（间隔 ≤60s）
        // → 第一条保留，其余标记
        let mut i = 0;
        while i < n {
            let mut j = i + 1;
            while j < n
                && events[j].input == events[i].input
                && events[j].picked_text == events[i].picked_text
                && events[j].ts - events[j - 1].ts <= 60
            {
                j += 1;
            }
            if j - i >= 3 {
                for k in i + 1..j {
                    flags.push((k, NoiseFlag::TeachingBurst));
                }
            }
            i = j;
        }

        flags.sort_by_key(|f| f.0);
        flags.dedup_by_key(|f| f.0);
        flags
    }

    /// 极简 JSON 字段提取（selections.jsonl 是 SelectionLogger 手工拼接的扁平结构，
    /// 无嵌套同名键冲突：input/picked/picked_text/ts 都是顶层键，candidates/features
    /// 数组内只有 text/freq/pinyin 不冲突）。逐字段定位 + 字符串 unescape，
    /// 比引入 serde_json 依赖更轻（x1core 保持零多余依赖）。
    fn parse_event(line: &str) -> Option<ReplayEvent> {
        let ts = extract_int(line, "\"ts\":")?;
        let input = extract_str(line, "\"input\":")?;
        let picked = extract_int(line, "\"picked\":")? as usize;
        let picked_text = extract_str(line, "\"picked_text\":")?;
        if input.is_empty() || picked_text.is_empty() {
            return None;
        }
        Some(ReplayEvent {
            ts,
            input,
            picked,
            picked_text,
        })
    }

    fn extract_int(line: &str, key: &str) -> Option<i64> {
        let start = line.find(key)? + key.len();
        let rest = &line[start..];
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '-')?;
        rest[..end].parse().ok()
    }

    /// 提取 `"key":"value"` 的字符串值（处理转义：\" \\ \n \r \t \uXXXX）。
    fn extract_str(line: &str, key: &str) -> Option<String> {
        let start = line.find(key)? + key.len();
        let rest = &line[start..];
        if !rest.starts_with('"') {
            return None;
        }
        let mut out = String::new();
        let mut chars = rest[1..].chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        let code = u32::from_str_radix(&hex, 16).ok()?;
                        out.push(char::from_u32(code)?);
                    }
                    other => out.push(other),
                },
                c => out.push(c),
            }
        }
        None // 未闭合引号
    }

    /// 会话间隔：超过 5 分钟无提交视为新会话（context 重置）。
    const SESSION_GAP_SECS: i64 = 300;
    /// context 推进上限（与引擎 CONTEXT_HISTORY_SIZE 对齐）。
    const SESSION_CTX_CAP: usize = 30;

    struct PosStat {
        total: usize,
        hit1: usize,
        hit3: usize,
        /// picked_text 在当前候选列表中的位置分布
        pos_buckets: [usize; 7], // 1 / 2 / 3 / 4-5 / 6-10 / 11-20 / 21+或不在榜
    }

    impl PosStat {
        fn new() -> Self {
            Self {
                total: 0,
                hit1: 0,
                hit3: 0,
                pos_buckets: [0; 7],
            }
        }
        fn record(&mut self, pos: Option<usize>) {
            self.total += 1;
            match pos {
                Some(0) => {
                    self.hit1 += 1;
                    self.hit3 += 1;
                    self.pos_buckets[0] += 1;
                }
                Some(p) => {
                    if p <= 2 {
                        self.hit3 += 1;
                    }
                    let b = match p {
                        1 => 1,
                        2 => 2,
                        3..=4 => 3,
                        5..=9 => 4,
                        10..=19 => 5,
                        _ => 6,
                    };
                    self.pos_buckets[b] += 1;
                }
                None => self.pos_buckets[6] += 1,
            }
        }
        fn rate(&self, n: usize) -> f64 {
            if self.total == 0 {
                0.0
            } else {
                n as f64 / self.total as f64
            }
        }
    }

    fn json_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out
    }

    /// 文件 sha256（纯 Rust 实现，跨平台一致；读取失败返回 "unknown"）。
    /// 原实现 shell out 系统 `shasum`，Windows 无可执行文件导致静默失败、
    /// 溯源字段恒为 "unknown"，见 `crate::sha256` 模块文档。
    fn sha256_of(path: &str) -> String {
        crate::sha256::sha256_of_file(path).unwrap_or_else(|| "unknown".to_string())
    }

    fn git_commit() -> String {
        std::process::Command::new("git")
            .args(["rev-parse", "--short", "HEAD"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    }

    #[test]
    fn test_parse_event_basic() {
        let line = r#"{"ts":1753800000,"input":"nihao","picked":0,"picked_text":"你好","context":[],"candidates":[{"text":"你好","freq":9000,"pinyin":"ni hao"}],"features":[]}"#;
        let e = parse_event(line).unwrap();
        assert_eq!(e.ts, 1753800000);
        assert_eq!(e.input, "nihao");
        assert_eq!(e.picked, 0);
        assert_eq!(e.picked_text, "你好");
    }

    #[test]
    fn test_parse_event_escaped() {
        let line = r#"{"ts":1,"input":"a\"b","picked":2,"picked_text":"x\\y"}"#;
        let e = parse_event(line).unwrap();
        assert_eq!(e.input, "a\"b");
        assert_eq!(e.picked, 2);
        assert_eq!(e.picked_text, "x\\y");
    }

    #[test]
    fn test_parse_event_malformed() {
        assert!(parse_event("").is_none());
        assert!(parse_event("{}").is_none());
        assert!(parse_event(r#"{"ts":1,"input":"","picked":0,"picked_text":"x"}"#).is_none());
    }

    fn ev(ts: i64, input: &str, text: &str) -> ReplayEvent {
        ReplayEvent {
            ts,
            input: input.to_string(),
            picked: 0,
            picked_text: text.to_string(),
        }
    }

    #[test]
    fn test_flag_noise_correction_seq() {
        // 同 input 连续换词：前两条标记，最后一条保留
        let events = vec![
            ev(100, "youg", "有关"),
            ev(130, "youg", "有个"),  // ≤120s 换词 → 第一条标记
            ev(500, "nihao", "你好"), // 无关事件打断
            ev(600, "youg", "有关"),  // 新序列（中间夹了其他输入）
        ];
        let flags = flag_noise(&events);
        assert_eq!(flags.len(), 1);
        assert_eq!(flags[0], (0, NoiseFlag::CorrectionSeq));
    }

    #[test]
    fn test_flag_noise_teaching_burst() {
        // 背靠背连击 ≥3：第一条保留，其余标记
        let events = vec![
            ev(100, "yingguo", "因果"),
            ev(110, "yingguo", "因果"),
            ev(120, "yingguo", "因果"),
            ev(130, "yingguo", "因果"),
        ];
        let flags = flag_noise(&events);
        assert_eq!(flags.len(), 3);
        assert!(flags.iter().all(|(_, f)| *f == NoiseFlag::TeachingBurst));
        assert_eq!(flags[0].0, 1); // 下标 0（第一条）保留
    }

    #[test]
    fn test_flag_noise_no_false_positive() {
        // 正常打字：同 input 换词但中间夹其他输入 / 间隔超窗 → 不标记
        let events = vec![
            ev(100, "de", "的"),
            ev(110, "le", "了"),
            ev(130, "de", "得"), // 中间夹了 le，且是真意图（的地得多义）
            ev(400, "de", "的"), // 间隔 >120s
        ];
        assert!(flag_noise(&events).is_empty());
    }

    /// 回放主流程（测量工具，不 assert 阈值——指标变化由人读 JSON 判断）。
    #[test]
    fn eval_replay() {
        let chain = std::env::var("X1_REPLAY_CHAIN").unwrap_or_else(|_| "1".to_string()) != "0";

        // 当前数据目录：按指针解析（指针指向自定义目录时，默认目录里留下的是迁移前的旧库，
        // 不读指针就会读到陈旧数据）。定位不到不猜成别的目录——见 x1core::data_dir。
        let located = crate::data_dir::resolve();
        let data_dir = located.as_ref().ok().map(|(d, _)| d.clone());
        let dir_note = match &located {
            Ok((_, how)) => how.describe().to_string(),
            Err(miss) => format!("定位不到数据目录（环境变量 {miss} 缺失）"),
        };
        let dir_path_note = match &data_dir {
            Some(d) => format!("{dir_note}：{}", d.display()),
            None => dir_note.clone(),
        };

        let lookup = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let source = match decide_source(&lookup, data_dir.as_deref()) {
            Ok(s) => s,
            Err(why) => {
                eprintln!("[eval_replay] 数据源配置有问题，停止（不回落成另一种模式）：\n  {why}");
                return;
            }
        };
        // 一律复制副本再打开：绝不直接打开活动库或仓库种子（锁冲突、构造期迁移写入）。
        let prepared = match prepare(
            &source,
            &lookup,
            data_dir.as_deref(),
            &dir_note,
            &crate::test_tmp::dir(),
        ) {
            Ok(p) => p,
            Err(why) => {
                eprintln!("[eval_replay] {why}，跳过（非失败）");
                return;
            }
        };
        let db_path = prepared.dict.to_string_lossy().into_owned();
        let user_db_path = prepared
            .user
            .as_ref()
            .map(|u| u.to_string_lossy().into_owned());

        let log_path = std::env::var("X1_REPLAY_LOG")
            .ok()
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| data_dir.as_ref().map(|d| d.join("selections.jsonl")));
        let Some(log_path) = log_path else {
            eprintln!(
                "[eval_replay] 没给 X1_REPLAY_LOG，也定位不到数据目录来找 selections.jsonl，跳过（非失败）"
            );
            return;
        };
        let log_path = log_path.to_string_lossy().into_owned();

        let content = match std::fs::read_to_string(&log_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[eval_replay] 日志不可读 {log_path}: {e}，跳过（非失败）");
                return;
            }
        };
        let mut events: Vec<ReplayEvent> = content.lines().filter_map(parse_event).collect();
        events.sort_by_key(|e| e.ts);
        if events.is_empty() {
            eprintln!("[eval_replay] 无有效记录，跳过");
            return;
        }

        // v2 噪音标记（推断式高置信规则；标记分段而非删除）
        let flags = flag_noise(&events);
        let flagged: std::collections::HashMap<usize, NoiseFlag> = flags.iter().copied().collect();

        let mut engine = match open_replay_engine(&prepared) {
            Ok(e) => e,
            Err(e) => {
                eprintln!(
                    "[eval_replay] 副本打开失败（{}）{db_path}: {e}，跳过（非失败）",
                    prepared.describe
                );
                return;
            }
        };
        // 智能单词识别关闭：行为回放测中文候选行为，
        // 英文候选会改变候选位次——与 eval_baseline 同口径关闭。
        engine.set_smart_word_zh_enabled(false);

        // 三栏统计：全集 / 干净集 / 噪音集（防线二：过滤改变可见）
        let mut overall = PosStat::new();
        let mut clean = PosStat::new();
        let mut noise = PosStat::new();
        // 干净集细分
        let mut seg_was_top1 = PosStat::new();
        let mut seg_corrected = PosStat::new();
        let mut len_buckets: [PosStat; 4] = [
            PosStat::new(),
            PosStat::new(),
            PosStat::new(),
            PosStat::new(),
        ]; // input 字母数 1-2 / 3-6 / 7-12 / 13+

        let mut session_ctx: Vec<String> = Vec::new();
        let mut last_ts: i64 = 0;
        let t0 = std::time::Instant::now();
        // 每条事件的回放位置（第二遍生成未修复样本时复用，不重复跑 process）
        let mut positions: Vec<Option<usize>> = Vec::with_capacity(events.len());
        let dump_path = std::env::var("X1_REPLAY_DUMP").ok();
        let mut dump: Vec<String> = Vec::new();

        for (idx, ev) in events.iter().enumerate() {
            if chain {
                if ev.ts - last_ts > SESSION_GAP_SECS {
                    session_ctx.clear();
                }
                last_ts = ev.ts;
                engine.context = session_ctx.clone();
            }
            // 回放：当前引擎 + 当前 DB +（链式）重建上下文，重跑当时输入。
            // 注意：噪音事件也推进 context——上下文要镜像真实打字过程，
            // 过滤只影响计分桶，不影响世界状态。
            let cands = engine.process(&ev.input);
            let pos = cands.iter().position(|c| c.text.as_ref() == ev.picked_text);
            positions.push(pos);
            if dump_path.is_some() {
                let top1 = cands
                    .first()
                    .map(|c| c.text.to_string())
                    .unwrap_or_default();
                dump.push(format!(
                    "{{\"i\":{},\"input\":\"{}\",\"want\":\"{}\",\"pos\":{},\"top1\":\"{}\",\"picked\":{},\"noise\":{}}}",
                    idx,
                    json_escape(&ev.input),
                    json_escape(&ev.picked_text),
                    pos.map(|p| p + 1).unwrap_or(0),
                    json_escape(&top1),
                    ev.picked,
                    flagged.contains_key(&idx)
                ));
            }

            overall.record(pos);
            match flagged.get(&idx) {
                Some(_) => noise.record(pos),
                None => {
                    clean.record(pos);
                    if ev.picked == 0 {
                        seg_was_top1.record(pos);
                    } else {
                        seg_corrected.record(pos);
                    }
                    let lb = match ev.input.len() {
                        1..=2 => 0,
                        3..=6 => 1,
                        7..=12 => 2,
                        _ => 3,
                    };
                    len_buckets[lb].record(pos);
                }
            }

            if chain {
                session_ctx.push(ev.picked_text.clone());
                if session_ctx.len() > SESSION_CTX_CAP {
                    session_ctx.remove(0);
                }
            }
        }
        let elapsed = t0.elapsed();
        if let Some(path) = &dump_path {
            match std::fs::write(path, dump.join("\n") + "\n") {
                Ok(()) => println!("  逐条结果已写入 {path}"),
                Err(e) => eprintln!("[eval_replay] 逐条结果写入失败 {path}: {e}"),
            }
        }

        // 控制台摘要
        println!(
            "\n========== 行为回放（{} 条，链式={}，噪音标记 {} 条） ==========",
            overall.total,
            chain,
            flagged.len()
        );
        println!("  耗时: {:?}", elapsed);
        println!("  数据源: {}", prepared.describe);
        println!(
            "  词库副本: {db_path}{}",
            user_db_path
                .as_ref()
                .map(|u| format!("；用户库副本: {u}"))
                .unwrap_or_default()
        );
        println!("  数据目录: {dir_path_note}");
        println!(
            "  词库副本 sha256: {}{}",
            sha256_of(&db_path),
            user_db_path
                .as_ref()
                .map(|u| format!("；用户库副本 sha256: {}", sha256_of(u)))
                .unwrap_or_default()
        );
        println!("  （未加载微型语法模型，与输入法现场不同；只重建上文、不学习）");
        let print_stat = |name: &str, s: &PosStat| {
            println!(
                "  {name:22} n={:<5} 首选命中 {:.1}%  前三命中 {:.1}%  | 位置分布 1:{} 2:{} 3:{} 4-5:{} 6-10:{} 11-20:{} 20+:{}",
                s.total,
                s.rate(s.hit1) * 100.0,
                s.rate(s.hit3) * 100.0,
                s.pos_buckets[0], s.pos_buckets[1], s.pos_buckets[2],
                s.pos_buckets[3], s.pos_buckets[4], s.pos_buckets[5], s.pos_buckets[6],
            );
        };
        print_stat("全集", &overall);
        print_stat("干净集", &clean);
        print_stat("噪音集（被标记）", &noise);
        println!("  --- 干净集细分 ---");
        print_stat("当时即首选(picked=0)", &seg_was_top1);
        print_stat("用户纠正过(picked>0)", &seg_corrected);
        for (i, name) in ["1-2字母", "3-6字母", "7-12字母", "13+字母"]
            .iter()
            .enumerate()
        {
            print_stat(name, &len_buckets[i]);
        }

        // 复核清单（防线三：被标记事件逐条可见，供人工否决）
        println!("\n  --- 复核清单（被标记为噪音的事件，前 30 条；全量在 JSON）---");
        for (idx, flag) in flags.iter().take(30) {
            let ev = &events[*idx];
            println!(
                "    [{}] ts={} {} → 「{}」",
                flag.label(),
                ev.ts,
                ev.input,
                ev.picked_text
            );
        }
        if flags.len() > 30 {
            println!("    ... 其余 {} 条见 JSON", flags.len() - 30);
        }

        // 干净集纠正事件里现在仍非首选的样本（最多 30 条，供人工归因）
        println!("\n  --- 干净集纠正事件未修复样本（picked>0 且当前仍非首选，前 30 条）---");
        let mut samples: Vec<String> = Vec::new();
        for (idx, ev) in events.iter().enumerate() {
            if flagged.contains_key(&idx) || ev.picked == 0 {
                continue;
            }
            let pos = positions[idx];
            if pos != Some(0) && samples.len() < 30 {
                let line = format!(
                    "    {} 想要「{}」（位置{}）",
                    ev.input,
                    ev.picked_text,
                    pos.map(|p| (p + 1).to_string())
                        .unwrap_or_else(|| "榜外".to_string())
                );
                println!("{line}");
                samples.push(line);
            }
        }

        // JSON 落盘（带指纹，跨次对比可追溯）
        let stat_json = |s: &PosStat| {
            format!(
            "{{\"total\": {}, \"hit1\": {}, \"hit1_rate\": {:.4}, \"hit3_rate\": {:.4}, \"pos\": {:?}}}",
            s.total, s.hit1, s.rate(s.hit1), s.rate(s.hit3), s.pos_buckets
        )
        };
        let audit_json = flags
            .iter()
            .map(|(idx, flag)| {
                let ev = &events[*idx];
                format!(
                    "{{\"flag\": \"{}\", \"ts\": {}, \"input\": \"{}\", \"picked_text\": \"{}\"}}",
                    flag.label(),
                    ev.ts,
                    json_escape(&ev.input),
                    json_escape(&ev.picked_text)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let json = format!(
            "{{\n  \"version\": 2,\n  \"mode\": \"{}\",\n  \"source\": \"{}\",\n  \"data_dir\": \"{}\",\n  \"data_dir_resolution\": \"{}\",\n  \"user_db_path\": \"{}\",\n  \"user_db_sha256\": \"{}\",\n  \"git_commit\": \"{}\",\n  \"db_path\": \"{}\",\n  \"db_sha256\": \"{}\",\n  \"log_path\": \"{}\",\n  \"log_sha256\": \"{}\",\n  \"chain\": {},\n  \"elapsed_ms\": {},\n  \"overall\": {},\n  \"clean\": {},\n  \"noise\": {},\n  \"was_top1\": {},\n  \"corrected\": {},\n  \"len_1_2\": {},\n  \"len_3_6\": {},\n  \"len_7_12\": {},\n  \"len_13p\": {},\n  \"audit\": [{}],\n  \"unfixed_samples\": [{}]\n}}\n",
            if prepared.user.is_some() {
                "split"
            } else {
                "single"
            },
            json_escape(&prepared.describe),
            json_escape(
                &data_dir
                    .as_ref()
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            json_escape(&dir_note),
            json_escape(user_db_path.as_deref().unwrap_or("")),
            user_db_path
                .as_ref()
                .map(|u| sha256_of(u))
                .unwrap_or_default(),
            git_commit(),
            json_escape(&db_path),
            sha256_of(&db_path),
            json_escape(&log_path),
            sha256_of(&log_path),
            chain,
            elapsed.as_millis(),
            stat_json(&overall),
            stat_json(&clean),
            stat_json(&noise),
            stat_json(&seg_was_top1),
            stat_json(&seg_corrected),
            stat_json(&len_buckets[0]),
            stat_json(&len_buckets[1]),
            stat_json(&len_buckets[2]),
            stat_json(&len_buckets[3]),
            audit_json,
            samples.iter().map(|s| format!("\"{}\"", json_escape(s))).collect::<Vec<_>>().join(", "),
        );
        let json_path = eval_json_path();
        let _ = std::fs::write(&json_path, json);
        println!("\nJSON 已写入 {}", json_path.display());
    }

    /// 假的环境变量表。
    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| m.get(k).cloned()
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let d = crate::test_tmp::dir().join(format!(
            "x1_replay_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn source_defaults_to_single_and_never_mixes_modes() {
        let nowhere = std::path::Path::new("/nowhere/x1pinyin");
        assert_eq!(
            decide_source(&env(&[]), None).unwrap(),
            Source::Single(Origin::RepoSeed),
            "定位不到数据目录：单库、仓库种子"
        );
        assert_eq!(
            decide_source(&env(&[]), Some(nowhere)).unwrap(),
            Source::Single(Origin::RepoSeed),
            "数据目录里没有库：仓库种子"
        );
        assert_eq!(
            decide_source(&env(&[("X1_REPLAY_DB", "/tmp/a.db")]), None).unwrap(),
            Source::Single(Origin::Explicit)
        );
        assert_eq!(
            decide_source(
                &env(&[("X1_REPLAY_SPLIT", "0"), ("X1_REPLAY_DB", "/tmp/a.db")]),
                None
            )
            .unwrap(),
            Source::Single(Origin::Explicit),
            "SPLIT=0 等于没开"
        );
        let why = decide_source(&env(&[("X1_REPLAY_DICT_DB", "/tmp/d.db")]), None).unwrap_err();
        assert!(
            why.contains("X1_REPLAY_SPLIT=1"),
            "只给一个双库变量要报错并说明怎么改: {why}"
        );
        assert!(decide_source(&env(&[("X1_REPLAY_USER_DB", "/tmp/u.db")]), Some(nowhere)).is_err());
        assert!(
            decide_source(
                &env(&[("X1_REPLAY_SPLIT", "1"), ("X1_REPLAY_DB", "/tmp/a.db")]),
                Some(nowhere)
            )
            .is_err(),
            "SPLIT 与 DB 互斥"
        );
        let why = decide_source(&env(&[("X1_REPLAY_SPLIT", "1")]), None).unwrap_err();
        assert!(
            why.contains("X1_REPLAY_DICT_DB") && why.contains(crate::data_dir::missing_env_name()),
            "定位不到数据目录：报错并要求显式给路径，不回落单库: {why}"
        );
    }

    #[test]
    fn source_split_resolves_each_db_independently() {
        let nowhere = std::path::Path::new("/nowhere/x1pinyin");
        assert_eq!(
            decide_source(&env(&[("X1_REPLAY_SPLIT", "1")]), Some(nowhere)).unwrap(),
            Source::Split {
                dict: Origin::DataDir,
                user: Origin::DataDir
            }
        );
        assert_eq!(
            decide_source(
                &env(&[
                    ("X1_REPLAY_SPLIT", "1"),
                    ("X1_REPLAY_DICT_DB", "/tmp/d.db"),
                    ("X1_REPLAY_USER_DB", "/tmp/u.db")
                ]),
                None
            )
            .unwrap(),
            Source::Split {
                dict: Origin::Explicit,
                user: Origin::Explicit
            },
            "两个都显式给：不需要数据目录"
        );
        assert_eq!(
            decide_source(
                &env(&[("X1_REPLAY_SPLIT", "1"), ("X1_REPLAY_DICT_DB", "/tmp/d.db")]),
                Some(nowhere)
            )
            .unwrap(),
            Source::Split {
                dict: Origin::Explicit,
                user: Origin::DataDir
            }
        );
        // 单库默认：数据目录里有 dict.db 才取它，否则仓库种子
        let tmp = scratch_dir("src");
        assert_eq!(
            decide_source(&env(&[]), Some(&tmp)).unwrap(),
            Source::Single(Origin::RepoSeed)
        );
        std::fs::write(tmp.join("dict.db"), b"x").unwrap();
        assert_eq!(
            decide_source(&env(&[]), Some(&tmp)).unwrap(),
            Source::Single(Origin::DataDir)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 双库副本确实带上了用户库里的学习数据；同一份词库换成没学过的用户库、或走单库，
    /// 都没有。复制时 `-wal` / `-shm` 伴生文件要跟着走。
    #[test]
    fn split_copies_carry_user_learning() {
        use crate::storage::{Storage, X1DictWord};
        let tmp = scratch_dir("split");
        let (dict, user) = (tmp.join("dict.db"), tmp.join("user.db"));
        let (dict_s, user_s) = (
            dict.to_string_lossy().into_owned(),
            user.to_string_lossy().into_owned(),
        );
        {
            let mut s = Storage::open_split(&dict_s, &user_s).unwrap();
            s.import_x1dict_batch(&[
                X1DictWord {
                    simplified: "统一".into(),
                    pinyin: "tong yi".into(),
                    freq: 3000,
                    ..Default::default()
                },
                X1DictWord {
                    simplified: "做法".into(),
                    pinyin: "zuo fa".into(),
                    freq: 2637,
                    ..Default::default()
                },
            ])
            .unwrap();
            s.replace_input_mappings(&[("tongyizuofa".into(), "统一做法".into(), 2)])
                .unwrap();
            s.replace_counts(&[("统一做法".into(), 2)]).unwrap();
        }
        // 模拟活库还带着 WAL 伴生文件
        std::fs::write(format!("{user_s}-wal"), b"wal").unwrap();

        let open_with = |pairs: &[(&str, &str)]| {
            let lookup = env(pairs);
            let src = decide_source(&lookup, None).unwrap();
            let prepared = prepare(&src, &lookup, None, "测试", &tmp).unwrap();
            open_replay_engine(&prepared).unwrap()
        };
        let split = [
            ("X1_REPLAY_SPLIT", "1"),
            ("X1_REPLAY_DICT_DB", dict_s.as_str()),
            ("X1_REPLAY_USER_DB", user_s.as_str()),
        ];
        let lookup = env(&split);
        let src = decide_source(&lookup, None).unwrap();
        let prepared = prepare(&src, &lookup, None, "测试", &tmp).unwrap();
        // 副本必须是源文件的完整拷贝（曾因和别的测试共用副本文件名被盖成小库）
        let size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        assert!(
            size(&prepared.dict) >= size(&dict)
                && size(prepared.user.as_ref().unwrap()) >= size(&user),
            "副本应是源文件的完整拷贝: 词库 {} vs {}，用户库 {} vs {}",
            size(&prepared.dict),
            size(&dict),
            size(prepared.user.as_ref().unwrap()),
            size(&user)
        );
        assert!(
            prepared.describe.contains("带用户学习数据"),
            "{}",
            prepared.describe
        );
        assert!(
            prepared.describe.contains("显式路径"),
            "{}",
            prepared.describe
        );
        assert!(
            std::fs::metadata(format!("{}-wal", prepared.user.as_ref().unwrap().display())).is_ok(),
            "WAL 伴生文件要跟着复制"
        );
        let engine = open_replay_engine(&prepared).unwrap();
        assert!(
            engine.green_memo.contains_key("tongyizuofa"),
            "双库副本应带上学过的映射"
        );
        drop(engine);

        let blank = tmp.join("blank_user.db");
        {
            let _ = Storage::open_split(&dict_s, blank.to_str().unwrap()).unwrap();
        }
        let blank_s = blank.to_string_lossy().into_owned();
        let with_blank = [
            ("X1_REPLAY_SPLIT", "1"),
            ("X1_REPLAY_DICT_DB", dict_s.as_str()),
            ("X1_REPLAY_USER_DB", blank_s.as_str()),
        ];
        let engine = open_with(&with_blank);
        assert!(
            !engine.green_memo.contains_key("tongyizuofa"),
            "学习数据来自用户库，不来自词库"
        );
        drop(engine);

        let engine = open_with(&[("X1_REPLAY_DB", dict_s.as_str())]);
        assert!(
            !engine.green_memo.contains_key("tongyizuofa"),
            "单库模式不带用户学习数据"
        );
        drop(engine);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
