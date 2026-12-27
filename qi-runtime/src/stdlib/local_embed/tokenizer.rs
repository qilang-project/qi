//! 两种分词：BERT 的 WordPiece 与 XLM-RoBERTa 的 SentencePiece（unigram）。

use hashbrown::HashMap;
use unicode_general_category::{get_general_category, GeneralCategory as Cat};
use unicode_normalization::UnicodeNormalization;

type Vocab<V> = HashMap<&'static [u8], V, ahash::RandomState>;

pub enum Tokenizer {
    WordPiece(WordPiece),
    Unigram(Unigram),
}

impl Tokenizer {
    /// 文本 → 词表编号，含首尾标记，不超过 limit 个。
    pub fn encode(&self, text: &str, limit: usize) -> Vec<u32> {
        match self {
            Tokenizer::WordPiece(t) => t.encode(text, limit),
            Tokenizer::Unigram(t) => t.encode(text, limit),
        }
    }
}

// ── WordPiece ──

pub struct WordPiece {
    vocab: Vocab<u32>,
    lower: bool,
    cls: u32,
    sep: u32,
    unk: u32,
}

/// 超过这么多字符的词 BERT 直接当未知
const LONGEST_WORD: usize = 100;

impl WordPiece {
    pub fn new(file: Vec<u8>, lower: bool) -> Result<Self, String> {
        let file: &'static [u8] = Vec::leak(file);
        let mut vocab = Vocab::default();
        for (id, line) in file.split(|b| *b == b'\n').enumerate() {
            vocab.insert(line.strip_suffix(b"\r").unwrap_or(line), id as u32);
        }
        let mark = |m: &str| {
            vocab
                .get(m.as_bytes())
                .copied()
                .ok_or_else(|| format!("词表里没有 {m}"))
        };
        let (cls, sep, unk) = (mark("[CLS]")?, mark("[SEP]")?, mark("[UNK]")?);
        Ok(Self {
            vocab,
            lower,
            cls,
            sep,
            unk,
        })
    }

    fn encode(&self, text: &str, limit: usize) -> Vec<u32> {
        let mut ids = vec![self.cls];
        // 小写模型去重音：分解后重音是独立的 Mn 字符
        if self.lower {
            self.words(text.nfd(), limit, &mut ids);
        } else {
            self.words(text.chars(), limit, &mut ids);
        }
        ids.truncate(limit - 1);
        ids.push(self.sep);
        ids
    }

    fn words(&self, chars: impl Iterator<Item = char>, limit: usize, ids: &mut Vec<u32>) {
        let mut word = String::new();
        for c in chars {
            if ids.len() >= limit {
                return;
            }
            if c.is_whitespace() {
                self.pieces(&std::mem::take(&mut word), ids);
                continue;
            }
            let cat = get_general_category(c);
            if c == char::REPLACEMENT_CHARACTER || is_other(cat) {
                continue;
            }
            if self.lower && cat == Cat::NonspacingMark {
                continue;
            }
            if is_han(c) || c.is_ascii_punctuation() || is_punct(cat) {
                self.pieces(&std::mem::take(&mut word), ids);
                self.pieces(c.encode_utf8(&mut [0; 4]), ids);
            } else if self.lower {
                word.extend(c.to_lowercase());
            } else {
                word.push(c);
            }
        }
        self.pieces(&word, ids);
    }

    /// 从左到右取词表里最长的片段；有一段不在词表里，整个词算未知。
    fn pieces(&self, word: &str, ids: &mut Vec<u32>) {
        if word.is_empty() {
            return;
        }
        if word.chars().count() > LONGEST_WORD {
            ids.push(self.unk);
            return;
        }
        let start = ids.len();
        let mut at = 0;
        let mut key = Vec::with_capacity(word.len() + 2);
        while at < word.len() {
            let found = (at + 1..=word.len())
                .rev()
                .filter(|end| word.is_char_boundary(*end))
                .find_map(|end| {
                    key.clear();
                    if at > 0 {
                        key.extend_from_slice(b"##");
                    }
                    key.extend_from_slice(&word.as_bytes()[at..end]);
                    self.vocab.get(key.as_slice()).map(|id| (*id, end))
                });
            let Some((id, end)) = found else {
                ids.truncate(start);
                ids.push(self.unk);
                return;
            };
            ids.push(id);
            at = end;
        }
    }
}

fn is_other(cat: Cat) -> bool {
    matches!(
        cat,
        Cat::Control | Cat::Format | Cat::Surrogate | Cat::PrivateUse | Cat::Unassigned
    )
}

fn is_punct(cat: Cat) -> bool {
    matches!(
        cat,
        Cat::ConnectorPunctuation
            | Cat::DashPunctuation
            | Cat::OpenPunctuation
            | Cat::ClosePunctuation
            | Cat::InitialPunctuation
            | Cat::FinalPunctuation
            | Cat::OtherPunctuation
    )
}

/// BERT 单独成词的汉字区段（不含假名与谚文）。
fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0x2A700..=0x2B81F
        | 0x2B820..=0x2CEAF | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F)
}

// ── SentencePiece unigram ──

pub struct Unigram {
    pieces: Vocab<(u32, f32)>,
    longest: usize,
    unknown: f32,
    chars: CharMap,
}

// XLM-RoBERTa 在 SentencePiece 编号前插了自己的标记，因此整体后移一位
const BOS: u32 = 0;
const EOS: u32 = 2;
const UNK: u32 = 3;

impl Unigram {
    /// 读 sentencepiece.bpe.model（protobuf）。
    pub fn new(file: Vec<u8>) -> Result<Self, String> {
        let file: &'static [u8] = Vec::leak(file);
        let mut pieces = Vocab::default();
        let (mut longest, mut lowest) = (0, f32::MAX);
        let mut chars = CharMap::default();
        let mut next = 0;
        for field in Fields(file) {
            match field? {
                (1, Value::Bytes(body)) => {
                    let (mut text, mut score, mut kind) = (&b""[..], 0.0, 1);
                    for field in Fields(body) {
                        match field? {
                            (1, Value::Bytes(b)) => text = b,
                            (2, Value::Fixed32(v)) => score = f32::from_bits(v),
                            (3, Value::Varint(v)) => kind = v,
                            _ => {}
                        }
                    }
                    next += 1;
                    // 只有普通片段(1)和用户自定义片段(4)参与匹配
                    if !matches!(kind, 1 | 4) || text.is_empty() {
                        continue;
                    }
                    pieces.insert(text, (next, score));
                    longest = longest.max(text.len());
                    lowest = lowest.min(score);
                }
                (3, Value::Bytes(body)) => {
                    for field in Fields(body) {
                        if let (2, Value::Bytes(b)) = field? {
                            chars = CharMap::parse(b)?;
                        }
                    }
                }
                _ => {}
            }
        }
        if pieces.is_empty() {
            return Err("分词模型里没有词片".into());
        }
        Ok(Self {
            pieces,
            longest,
            unknown: lowest - 10.0,
            chars,
        })
    }

    fn encode(&self, text: &str, limit: usize) -> Vec<u32> {
        let mut ids = vec![BOS];
        // 词片不跨空格，逐词切即可，够长就停
        for word in self.chars.normalize(text).split_whitespace() {
            self.cut(&format!("▁{word}"), &mut ids);
            if ids.len() >= limit {
                break;
            }
        }
        ids.truncate(limit - 1);
        ids.push(EOS);
        ids
    }

    /// Viterbi：总分最高的切法。
    fn cut(&self, word: &str, ids: &mut Vec<u32>) {
        let bytes = word.as_bytes();
        // 每个字节位置：(最好总分, 这一片从哪开始, 片编号)
        let mut best = vec![(f32::NEG_INFINITY, 0, 0); word.len() + 1];
        best[0].0 = 0.0;
        for (i, c) in word.char_indices() {
            let one = i + c.len_utf8();
            let far = word.len().min(i + self.longest);
            let mut covered = false;
            for end in (one..=far).filter(|e| word.is_char_boundary(*e)) {
                if let Some((id, score)) = self.pieces.get(&bytes[i..end]) {
                    let s = best[i].0 + score;
                    if s > best[end].0 {
                        best[end] = (s, i, *id);
                    }
                    covered |= end == one;
                }
            }
            if !covered {
                let s = best[i].0 + self.unknown;
                if s > best[one].0 {
                    best[one] = (s, i, UNK);
                }
            }
        }
        let start = ids.len();
        let mut at = word.len();
        while at > 0 {
            let (_, from, id) = best[at];
            at = from;
            // 相邻的未知字符算一个
            if id == UNK && ids[start..].last() == Some(&UNK) {
                continue;
            }
            ids.push(id);
        }
        ids[start..].reverse();
    }
}

/// SentencePiece 预编译的字符归一表：darts-clone 双数组字典树 + 以 0 结尾的替换文本。
#[derive(Default)]
struct CharMap {
    trie: Vec<u32>,
    text: &'static [u8],
}

impl CharMap {
    fn parse(b: &'static [u8]) -> Result<Self, String> {
        if b.is_empty() {
            return Ok(Self::default());
        }
        let bad = || "分词模型的字符表已损坏".to_string();
        let (size, rest) = b.split_first_chunk::<4>().ok_or_else(bad)?;
        let (trie, text) = rest
            .split_at_checked(u32::from_le_bytes(*size) as usize)
            .ok_or_else(bad)?;
        let (units, left) = trie.as_chunks::<4>();
        if !left.is_empty() {
            return Err(bad());
        }
        Ok(Self {
            trie: units.iter().map(|u| u32::from_le_bytes(*u)).collect(),
            text,
        })
    }

    fn normalize(&self, mut s: &str) -> String {
        let mut out = Vec::with_capacity(s.len());
        while let Some(c) = s.chars().next() {
            let n = match self.prefix(s.as_bytes()) {
                Some((to, n)) if s.is_char_boundary(n) => {
                    out.extend_from_slice(to);
                    n
                }
                _ => {
                    out.extend_from_slice(&s.as_bytes()[..c.len_utf8()]);
                    c.len_utf8()
                }
            };
            s = &s[n..];
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// 表里认识的最长前缀：(替换成什么, 吃掉几个字节)。
    fn prefix(&self, s: &[u8]) -> Option<(&'static [u8], usize)> {
        let offset = |unit: u32| (unit >> 10) << ((unit & (1 << 9)) >> 6);
        let mut at = offset(*self.trie.first()?);
        let mut found = None;
        for (i, c) in s.iter().enumerate() {
            at ^= *c as u32;
            let Some(unit) = self.trie.get(at as usize) else {
                break;
            };
            if unit & (1 << 31 | 0xff) != *c as u32 {
                break;
            }
            at ^= offset(*unit);
            let Some(leaf) = self.trie.get(at as usize) else {
                break;
            };
            if unit >> 8 & 1 == 1 {
                found = Some((leaf & 0x7fff_ffff, i + 1));
            }
        }
        let (at, n) = found?;
        let to = self.text.get(at as usize..)?;
        Some((to.split(|b| *b == 0).next()?, n))
    }
}

// ── protobuf 线格式（只读需要的几种字段）──

enum Value {
    Varint(u64),
    Fixed32(u32),
    Bytes(&'static [u8]),
    Other,
}

struct Fields(&'static [u8]);

impl Fields {
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (b, rest) = self.0.split_first()?;
            self.0 = rest;
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'static [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    fn field(&mut self) -> Option<(u64, Value)> {
        let tag = self.varint()?;
        let value = match tag & 7 {
            0 => Value::Varint(self.varint()?),
            1 => {
                self.take(8)?;
                Value::Other
            }
            2 => {
                let n = usize::try_from(self.varint()?).ok()?;
                Value::Bytes(self.take(n)?)
            }
            5 => Value::Fixed32(u32::from_le_bytes(self.take(4)?.try_into().ok()?)),
            _ => return None,
        };
        Some((tag >> 3, value))
    }
}

impl Iterator for Fields {
    type Item = Result<(u64, Value), String>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let field = self.field();
        if field.is_none() {
            self.0 = &[];
        }
        Some(field.ok_or_else(|| "分词模型文件已损坏".to_string()))
    }
}
