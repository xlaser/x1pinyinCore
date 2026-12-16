//! POS 因子化 LM 先验资产 `x1lm.bin` 的解码与查询。
//!
//! 字节级权威定义在构建工具链（编码 + `--check`），
//! 本模块是其 Rust 运行时镜像。
//!
//! 格式速记（小端，32 字节头 + payload，与 X1GM 同族）：
//! ```text
//! 头   magic "X1LM" | version:u16=1 | header_size:u16=32 | model_hash:u32
//!      | corpus_hash:u32 | timestamp_ns:u64（不参与哈希） | flags:u32 | payload_len:u32
//! payload  block 依 flags 位序（bit0=L1, bit1=L2, bit2=L3），每块：
//!      block_id:u8, row_count:u32, rows...
//!   L1(id=1) 类二元   prev:u8, next:u8, logp_q:i8   （log2P×4，clamp[-128,0]）
//!   L2(id=2) 类三元   c1:u8, c2:u8, c3:u8, logp_q:i8
//!   L3(id=3) 词条件   word_len:u8, word:[u8], class_id:u8, logp_q:i8
//!            （词按 UTF-8 字典序排列，二分查找）
//! ```
//!
//! 工程约束（与 grammar_micro 同款）：
//! - 只用 std，一次读入，无 mmap/无新依赖；
//! - 解码失败返回 Err，不 panic、不修复、不写文件；
//! - 查询零分配（二分查找只用栈上比较）；
//! - logp 全部构建期量化，运行时反量化只做除法（/4），无浮点对数。

use std::path::Path;
use std::time::Instant;

const MAGIC: [u8; 4] = *b"X1LM";
const VERSION: u16 = 1;
const HEADER_SIZE: u16 = 32;
/// 词性粗类数（与 grammar.rs POS_CLASSES 同序）。
pub const N_CLASSES: u8 = 13;

const FNV_OFFSET: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

fn fnv1a32(data: &[u8]) -> u32 {
    let mut h = FNV_OFFSET;
    for &b in data {
        h ^= b as u32;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// 量化步长：logp_q = round(log2P × 4)，反量化 /4。
const QSTEP: f64 = 4.0;

#[derive(Debug)]
pub enum LmFactorError {
    Io(std::io::Error),
    BadMagic,
    BadVersion(u16),
    BadHeaderSize(u16),
    HashMismatch { expected: u32, actual: u32 },
    PayloadLenMismatch { declared: usize, actual: usize },
    Truncated(&'static str),
    BadBlockId(u8),
    BadClassId(u8),
    UnsortedWords,
}

impl std::fmt::Display for LmFactorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::BadMagic => write!(f, "bad magic"),
            Self::BadVersion(v) => write!(f, "bad version {v}"),
            Self::BadHeaderSize(s) => write!(f, "bad header size {s}"),
            Self::HashMismatch { expected, actual } => {
                write!(f, "hash mismatch {expected:08x} != {actual:08x}")
            }
            Self::PayloadLenMismatch { declared, actual } => {
                write!(f, "payload len {declared} != {actual}")
            }
            Self::Truncated(ctx) => write!(f, "truncated at {ctx}"),
            Self::BadBlockId(id) => write!(f, "bad block id {id}"),
            Self::BadClassId(id) => write!(f, "bad class id {id}"),
            Self::UnsortedWords => write!(f, "L3 words not sorted"),
        }
    }
}

impl std::error::Error for LmFactorError {}

/// L3 词条件行（构建期主导粗类 + log2P(word|class) 量化）。
#[derive(Debug, Clone)]
struct WordEntry {
    word: Box<str>,
    class: u8,
    logp_q: i8,
}

#[derive(Debug, Default)]
pub struct LmFactor {
    version: u16,
    path: Option<String>,
    size_bytes: u64,
    model_hash: u32,
    corpus_hash: u32,
    load_micros: u128,
    /// L1：13×13 类二元 logp_q，索引 c1*13+c2。全矩阵（add-1 平滑）。
    bigram: Vec<i8>,
    /// L2：类三元稀疏表，键 c1<<16|c2<<8|c3。
    trigram: std::collections::HashMap<u32, i8>,
    /// L3：词条件表，UTF-8 字典序，二分查找。
    words: Vec<WordEntry>,
}

#[derive(Debug, Clone)]
pub struct LmFactorInfo {
    pub version: u16,
    pub path: Option<String>,
    pub size_bytes: u64,
    pub model_hash: u32,
    pub corpus_hash: u32,
    pub bigram_rows: usize,
    pub trigram_rows: usize,
    pub word_rows: usize,
    pub load_micros: u128,
}

impl LmFactor {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_loaded(&self) -> bool {
        self.path.is_some()
    }

    pub fn info(&self) -> LmFactorInfo {
        LmFactorInfo {
            version: self.version,
            path: self.path.clone(),
            size_bytes: self.size_bytes,
            model_hash: self.model_hash,
            corpus_hash: self.corpus_hash,
            bigram_rows: self.bigram.len(),
            trigram_rows: self.trigram.len(),
            word_rows: self.words.len(),
            load_micros: self.load_micros,
        }
    }

    pub fn load_from_path(path: &Path) -> Result<Self, LmFactorError> {
        let t0 = Instant::now();
        let blob = std::fs::read(path).map_err(LmFactorError::Io)?;
        let mut m = decode(&blob)?;
        m.path = Some(path.display().to_string());
        m.size_bytes = blob.len() as u64;
        m.load_micros = t0.elapsed().as_micros();
        Ok(m)
    }

    /// log2 P(c2|c1)（add-1 平滑，构建期量化）。未加载/越界返回保守地板 -20。
    pub fn class_bigram_logp(&self, c1: u8, c2: u8) -> f64 {
        if c1 >= N_CLASSES || c2 >= N_CLASSES || self.bigram.is_empty() {
            return -20.0;
        }
        self.bigram[(c1 as usize) * N_CLASSES as usize + c2 as usize] as f64 / QSTEP
    }

    /// log2 P(c3|c1,c2)。未观测返回 None（调用方决定回退）。
    pub fn class_trigram_logp(&self, c1: u8, c2: u8, c3: u8) -> Option<f64> {
        if c1 >= N_CLASSES || c2 >= N_CLASSES || c3 >= N_CLASSES {
            return None;
        }
        let key = ((c1 as u32) << 16) | ((c2 as u32) << 8) | c3 as u32;
        self.trigram.get(&key).map(|&q| q as f64 / QSTEP)
    }

    /// 词条件 (构建期主导粗类, log2P(word|class))。词不在 L3 返回 None。
    pub fn word_logp(&self, word: &str) -> Option<(u8, f64)> {
        self.words
            .binary_search_by(|e| e.word.as_ref().cmp(word))
            .ok()
            .map(|i| {
                let e = &self.words[i];
                (e.class, e.logp_q as f64 / QSTEP)
            })
    }
}

/// 解码光标（越界一律 Err，不 panic）。
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn take(&mut self, n: usize, ctx: &'static str) -> Result<&'a [u8], LmFactorError> {
        if self.pos + n > self.data.len() {
            return Err(LmFactorError::Truncated(ctx));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self, ctx: &'static str) -> Result<u8, LmFactorError> {
        Ok(self.take(1, ctx)?[0])
    }
    fn i8(&mut self, ctx: &'static str) -> Result<i8, LmFactorError> {
        Ok(self.take(1, ctx)?[0] as i8)
    }
    fn u16(&mut self, ctx: &'static str) -> Result<u16, LmFactorError> {
        let b = self.take(2, ctx)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self, ctx: &'static str) -> Result<u32, LmFactorError> {
        let b = self.take(4, ctx)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self, ctx: &'static str) -> Result<u64, LmFactorError> {
        let b = self.take(8, ctx)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
}

fn decode(blob: &[u8]) -> Result<LmFactor, LmFactorError> {
    if blob.len() < HEADER_SIZE as usize {
        return Err(LmFactorError::Truncated("header"));
    }
    let mut c = Cursor::new(blob);
    let magic = c.take(4, "magic")?;
    if magic != MAGIC {
        return Err(LmFactorError::BadMagic);
    }
    let version = c.u16("version")?;
    if version != VERSION {
        return Err(LmFactorError::BadVersion(version));
    }
    let header_size = c.u16("header_size")?;
    if header_size != HEADER_SIZE {
        return Err(LmFactorError::BadHeaderSize(header_size));
    }
    let model_hash = c.u32("model_hash")?;
    let corpus_hash = c.u32("corpus_hash")?;
    let _timestamp_ns = c.u64("timestamp")?;
    let flags = c.u32("flags")?;
    let payload_len = c.u32("payload_len")? as usize;
    let payload = c.take(payload_len, "payload")?;
    if c.pos != blob.len() {
        return Err(LmFactorError::PayloadLenMismatch {
            declared: blob.len() - HEADER_SIZE as usize,
            actual: payload_len,
        });
    }
    let actual_hash = fnv1a32(payload);
    if actual_hash != model_hash {
        return Err(LmFactorError::HashMismatch {
            expected: model_hash,
            actual: actual_hash,
        });
    }

    let mut m = LmFactor {
        version,
        model_hash,
        corpus_hash,
        ..Default::default()
    };
    let mut pc = Cursor::new(payload);
    // 块按 flags 位序出现：bit0→L1, bit1→L2, bit2→L3。
    for (bit, expected_id) in [(0u32, 1u8), (1, 2), (2, 3)] {
        if flags & (1 << bit) == 0 {
            continue;
        }
        let id = pc.u8("block_id")?;
        if id != expected_id {
            return Err(LmFactorError::BadBlockId(id));
        }
        let rows = pc.u32("row_count")? as usize;
        match id {
            1 => {
                if rows != (N_CLASSES as usize) * (N_CLASSES as usize) {
                    return Err(LmFactorError::Truncated("L1 row_count"));
                }
                m.bigram = vec![0i8; rows];
                for _ in 0..rows {
                    let prev = pc.u8("L1.prev")?;
                    let next = pc.u8("L1.next")?;
                    let q = pc.i8("L1.logp")?;
                    if prev >= N_CLASSES || next >= N_CLASSES {
                        return Err(LmFactorError::BadClassId(prev.max(next)));
                    }
                    m.bigram[(prev as usize) * N_CLASSES as usize + next as usize] = q;
                }
            }
            2 => {
                for _ in 0..rows {
                    let c1 = pc.u8("L2.c1")?;
                    let c2 = pc.u8("L2.c2")?;
                    let c3 = pc.u8("L2.c3")?;
                    let q = pc.i8("L2.logp")?;
                    if c1 >= N_CLASSES || c2 >= N_CLASSES || c3 >= N_CLASSES {
                        return Err(LmFactorError::BadClassId(c1.max(c2).max(c3)));
                    }
                    let key = ((c1 as u32) << 16) | ((c2 as u32) << 8) | c3 as u32;
                    m.trigram.insert(key, q);
                }
            }
            3 => {
                m.words.reserve(rows);
                let mut prev_word: Option<Box<str>> = None;
                for _ in 0..rows {
                    let len = pc.u8("L3.word_len")? as usize;
                    let wb = pc.take(len, "L3.word")?;
                    let word =
                        std::str::from_utf8(wb).map_err(|_| LmFactorError::Truncated("L3.utf8"))?;
                    let class = pc.u8("L3.class")?;
                    let q = pc.i8("L3.logp")?;
                    if class >= N_CLASSES {
                        return Err(LmFactorError::BadClassId(class));
                    }
                    if let Some(pw) = &prev_word {
                        if pw.as_ref() >= word {
                            return Err(LmFactorError::UnsortedWords);
                        }
                    }
                    prev_word = Some(word.into());
                    m.words.push(WordEntry {
                        word: word.into(),
                        class,
                        logp_q: q,
                    });
                }
            }
            _ => return Err(LmFactorError::BadBlockId(id)),
        }
    }
    if pc.pos != payload.len() {
        return Err(LmFactorError::PayloadLenMismatch {
            declared: payload.len(),
            actual: pc.pos,
        });
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构建一个最小合法 x1lm.bin blob（测试用编码器，与 Python 构建器同格式）。
    fn encode_blob(
        bigram: &[(u8, u8, i8)],
        trigram: &[(u8, u8, u8, i8)],
        words: &[(&str, u8, i8)],
    ) -> Vec<u8> {
        let mut payload = Vec::new();
        let flags = 7u32;
        // L1
        payload.push(1u8);
        payload.extend_from_slice(&(bigram.len() as u32).to_le_bytes());
        for &(p, n, q) in bigram {
            payload.extend_from_slice(&[p, n, q as u8]);
        }
        // L2
        payload.push(2u8);
        payload.extend_from_slice(&(trigram.len() as u32).to_le_bytes());
        for &(a, b, c, q) in trigram {
            payload.extend_from_slice(&[a, b, c, q as u8]);
        }
        // L3
        payload.push(3u8);
        payload.extend_from_slice(&(words.len() as u32).to_le_bytes());
        for &(w, cls, q) in words {
            payload.push(w.len() as u8);
            payload.extend_from_slice(w.as_bytes());
            payload.extend_from_slice(&[cls, q as u8]);
        }
        let hash = fnv1a32(&payload);
        let mut blob = Vec::new();
        blob.extend_from_slice(&MAGIC);
        blob.extend_from_slice(&VERSION.to_le_bytes());
        blob.extend_from_slice(&HEADER_SIZE.to_le_bytes());
        blob.extend_from_slice(&hash.to_le_bytes());
        blob.extend_from_slice(&0x1234_5678u32.to_le_bytes()); // corpus_hash
        blob.extend_from_slice(&0u64.to_le_bytes()); // timestamp
        blob.extend_from_slice(&flags.to_le_bytes());
        blob.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        blob.extend_from_slice(&payload);
        blob
    }

    fn full_bigram() -> Vec<(u8, u8, i8)> {
        let mut v = Vec::new();
        for c1 in 0..N_CLASSES {
            for c2 in 0..N_CLASSES {
                v.push((c1, c2, -8)); // log2P = -2
            }
        }
        v
    }

    #[test]
    fn loads_minimal_model_and_answers_queries() {
        let blob = encode_blob(
            &full_bigram(),
            &[(0, 1, 0, -4)], // n→v→n log2P=-1
            &[("个人", 0, -12), ("思考", 1, -16)],
        );
        let m = decode(&blob).expect("decode");
        assert!(m.bigram.len() == 169);
        assert_eq!(m.class_bigram_logp(0, 1), -2.0);
        assert_eq!(m.class_trigram_logp(0, 1, 0), Some(-1.0));
        assert_eq!(m.class_trigram_logp(1, 1, 1), None);
        assert_eq!(m.word_logp("个人"), Some((0, -3.0)));
        assert_eq!(m.word_logp("思考"), Some((1, -4.0)));
        assert_eq!(m.word_logp("不存在"), None);
    }

    #[test]
    fn empty_model_returns_conservative_floor() {
        let m = LmFactor::empty();
        assert!(!m.is_loaded());
        assert_eq!(m.class_bigram_logp(0, 1), -20.0);
        assert_eq!(m.class_trigram_logp(0, 1, 0), None);
        assert_eq!(m.word_logp("个人"), None);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut blob = encode_blob(&full_bigram(), &[], &[]);
        blob[0] = b'Y';
        assert!(matches!(decode(&blob), Err(LmFactorError::BadMagic)));
    }

    #[test]
    fn rejects_hash_mismatch() {
        let mut blob = encode_blob(&full_bigram(), &[], &[]);
        let last = blob.len() - 1;
        blob[last] ^= 0xFF; // 篡改 payload 末字节
        assert!(matches!(
            decode(&blob),
            Err(LmFactorError::HashMismatch { .. })
        ));
    }

    #[test]
    fn rejects_unsorted_words() {
        let blob = encode_blob(&full_bigram(), &[], &[("思考", 1, -16), ("个人", 0, -12)]);
        assert!(matches!(decode(&blob), Err(LmFactorError::UnsortedWords)));
    }

    #[test]
    fn rejects_truncated_payload() {
        let blob = encode_blob(&full_bigram(), &[], &[("个人", 0, -12)]);
        let cut = &blob[..blob.len() - 2];
        assert!(matches!(decode(cut), Err(LmFactorError::Truncated(_))));
    }

    #[test]
    fn rejects_bad_class_id() {
        let mut bg = full_bigram();
        bg[0] = (13, 0, -8); // 越界类 id
        let blob = encode_blob(&bg, &[], &[]);
        assert!(matches!(decode(&blob), Err(LmFactorError::BadClassId(13))));
    }

    /// 跨语言交叉验证：设 X1LM_TEST_ASSET 指向构建器产物时加载真实资产，
    /// 与 Python decode_model 比对（无 env 时 no-op，不依赖外部产物）。
    #[test]
    fn cross_validate_real_asset_if_present() {
        let Ok(path) = std::env::var("X1LM_TEST_ASSET") else {
            return;
        };
        let m = LmFactor::load_from_path(Path::new(&path)).expect("load real asset");
        assert!(m.is_loaded());
        assert_eq!(m.bigram.len(), 169);
        let (cls, lp) = m.word_logp("个人").expect("个人 in L3");
        assert!(cls < N_CLASSES);
        assert!(lp < 0.0 && lp > -20.0);
        eprintln!(
            "[cross] 个人 class={cls} logp={lp:.4} trigram_rows={}",
            m.trigram.len()
        );
    }

    #[test]
    fn out_of_range_class_query_is_safe() {
        let blob = encode_blob(&full_bigram(), &[], &[]);
        let m = decode(&blob).unwrap();
        assert_eq!(m.class_bigram_logp(13, 0), -20.0);
        assert_eq!(m.class_trigram_logp(0, 13, 0), None);
    }
}
