//! 标准库.本地嵌入 —— 进程内跑小型句向量模型：不要密钥、不要另起服务、不依赖 C 库。
//!
//! 做法与模型目录取自 CortexDB 的 pkg/localembed（MIT），同一段文本两边得到同样的向量。
//! 不主动下载任何东西；`安装` 之后可离线使用。

mod catalog;
mod encoder;
mod tokenizer;
mod weights;

use crate::stdlib::qi_str::rc_cstr_from_string;
use catalog::Model;
use encoder::Encoder;
use std::collections::HashMap;
use std::ffi::{c_char, CStr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokenizer::{Tokenizer, Unigram, WordPiece};

struct Embedder {
    net: Encoder,
    tokenizer: Tokenizer,
    mean_pooling: bool,
}

impl Embedder {
    fn load(dir: &Path, lower: bool, mean_pooling: bool) -> Result<Self, String> {
        let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"));
        let tokenizer = if dir.join("vocab.txt").exists() {
            Tokenizer::WordPiece(WordPiece::new(read("vocab.txt")?, lower)?)
        } else {
            Tokenizer::Unigram(Unigram::new(read("sentencepiece.bpe.model")?)?)
        };
        Ok(Self {
            net: Encoder::open(dir)?,
            tokenizer,
            mean_pooling,
        })
    }

    /// 单位长度的句向量。
    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let ids = self.tokenizer.encode(text, self.net.max_tokens);
        let rows = self.net.run(&ids);
        let mut v = rows[..self.net.dim].to_vec();
        if self.mean_pooling {
            for row in rows.chunks_exact(self.net.dim).skip(1) {
                encoder::add(&mut v, row);
            }
        }
        let norm = v.iter().map(|a| (*a as f64).powi(2)).sum::<f64>().sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return Err("模型没有给出可用的向量".into());
        }
        for a in &mut v {
            *a = (*a as f64 / norm) as f32;
        }
        Ok(v)
    }
}

/// 每个模型一个进程只载入一次。
fn open(model: &'static Model) -> Result<Arc<Embedder>, String> {
    static OPENED: Mutex<Option<HashMap<PathBuf, Arc<Embedder>>>> = Mutex::new(None);
    let dir = model.dir()?;
    let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
    let opened = opened.get_or_insert_default();
    if let Some(e) = opened.get(&dir) {
        return Ok(e.clone());
    }
    model.check_installed(&dir)?;
    let e = Embedder::load(&dir, model.lower, false)
        .map_err(|e| format!("模型 {}：{e}", model.name))?;
    if e.net.dim != model.dim {
        return Err(format!("模型 {} 的维度不对", model.name));
    }
    Ok(opened.entry(dir).or_insert(Arc::new(e)).clone())
}

fn embed(spec: &str, text: &str, query: bool) -> Result<String, String> {
    let model = catalog::find(spec)?;
    let embedder = open(model)?;
    let v = if query && !model.query_prefix.is_empty() {
        embedder.embed(&format!("{}{text}", model.query_prefix))?
    } else {
        embedder.embed(text)?
    };
    serde_json::to_string(&v).map_err(|e| e.to_string())
}

// ── FFI ──

fn arg(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: codegen 传来的是以 0 结尾的 Qi 字符串
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn error_text(r: Result<(), String>) -> *mut c_char {
    rc_cstr_from_string(r.err().unwrap_or_default())
}

/// 下载并校验模型；返回空串表示成功，否则是原因
#[no_mangle]
pub extern "C" fn qi_local_embed_install(model: *const c_char) -> *mut c_char {
    error_text(catalog::find(&arg(model)).and_then(|m| m.install(None)))
}

/// 从已有这些文件的目录安装
#[no_mangle]
pub extern "C" fn qi_local_embed_install_from(
    model: *const c_char,
    dir: *const c_char,
) -> *mut c_char {
    let dir = arg(dir);
    error_text(catalog::find(&arg(model)).and_then(|m| m.install(Some(Path::new(&dir)))))
}

/// 模型能不能用；返回空串表示能，否则是原因
#[no_mangle]
pub extern "C" fn qi_local_embed_check(model: *const c_char) -> *mut c_char {
    error_text(catalog::find(&arg(model)).and_then(open).map(|_| ()))
}

/// 供检索的文本 → 向量 JSON 数组；失败返回空串
#[no_mangle]
pub extern "C" fn qi_local_embed_text(model: *const c_char, text: *const c_char) -> *mut c_char {
    rc_cstr_from_string(embed(&arg(model), &arg(text), false).unwrap_or_default())
}

/// 查询 → 向量 JSON 数组；失败返回空串
#[no_mangle]
pub extern "C" fn qi_local_embed_query(model: *const c_char, text: *const c_char) -> *mut c_char {
    rc_cstr_from_string(embed(&arg(model), &arg(text), true).unwrap_or_default())
}

/// `local://名@版本`；不认识的模型返回空串
#[no_mangle]
pub extern "C" fn qi_local_embed_url(model: *const c_char) -> *mut c_char {
    rc_cstr_from_string(catalog::find(&arg(model)).map_or(String::new(), Model::url))
}

/// 向量维度；不认识的模型返回 0
#[no_mangle]
pub extern "C" fn qi_local_embed_dim(model: *const c_char) -> i64 {
    catalog::find(&arg(model)).map_or(0, |m| m.dim as i64)
}

/// 余弦低于它就不算相关；不认识的模型返回 0
#[no_mangle]
pub extern "C" fn qi_local_embed_floor(model: *const c_char) -> f64 {
    catalog::find(&arg(model)).map_or(0.0, |m| m.floor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Reference {
        text: String,
        ids: Vec<u32>,
        vector: Vec<f32>,
    }

    /// 随机小网络 + 裁剪过的真实分词表；want.json 是 Hugging Face tokenizers 与
    /// PyTorch transformers 的输出。
    fn matches_reference(archive: &str, lower: bool, mean_pooling: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/stdlib/local_embed/testdata")
            .join(archive);
        untar(&path, dir.path());
        let e = Embedder::load(dir.path(), lower, mean_pooling).unwrap();
        let want: Vec<Reference> =
            serde_json::from_slice(&std::fs::read(dir.path().join("want.json")).unwrap()).unwrap();
        assert!(want.len() >= 15);
        for r in want {
            let ids = e.tokenizer.encode(&r.text, e.net.max_tokens);
            assert_eq!(ids, r.ids, "{:.40}", r.text);
            let got = e.embed(&r.text).unwrap();
            assert_eq!(got.len(), r.vector.len());
            for (a, b) in got.iter().zip(&r.vector) {
                assert!((a - b).abs() < 5e-6, "{:.40}: {a} / {b}", r.text);
            }
        }
    }

    /// 测试包只有普通小文件，够用即可：512 字节头 + 按 512 补齐的内容。
    fn untar(archive: &Path, to: &Path) {
        use std::io::Read;
        let mut b = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(archive).unwrap())
            .read_to_end(&mut b)
            .unwrap();
        let mut at = 0;
        while b[at] != 0 {
            let text = |r: std::ops::Range<usize>| {
                let s = &b[at + r.start..at + r.end];
                let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
                std::str::from_utf8(&s[..end]).unwrap().trim().to_string()
            };
            let size = usize::from_str_radix(&text(124..136), 8).unwrap();
            let name = text(0..100);
            let name = Path::new(&name).file_name().unwrap();
            std::fs::write(to.join(name), &b[at + 512..at + 512 + size]).unwrap();
            at += 512 + size.next_multiple_of(512);
        }
    }

    #[test]
    fn bert_matches_the_reference() {
        matches_reference("bert.tar.gz", true, true);
    }

    #[test]
    fn xlm_roberta_matches_the_reference() {
        matches_reference("xlm-roberta.tar.gz", false, false);
    }

    #[test]
    fn models_are_found_by_name_alias_and_url() {
        for m in catalog::MODELS {
            for spec in [m.name, m.alias, &m.alias.to_uppercase(), &m.url()] {
                assert_eq!(catalog::find(spec).unwrap().name, m.name);
            }
            assert!(catalog::find(&format!("local://{}@0000", m.name)).is_err());
        }
        assert!(catalog::find("nope").is_err());
    }

    #[test]
    fn a_damaged_copy_is_not_installed() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(from.path().join("config.json"), "{}").unwrap();
        // 本模块只有这个测试碰这个变量
        std::env::set_var("CORTEXDB_MODELS_DIR", to.path());
        let m = catalog::find("english").unwrap();
        assert!(m.install(Some(from.path())).is_err());
        assert!(!m.dir().unwrap().join("config.json").exists());
        assert!(m.check_installed(&m.dir().unwrap()).is_err());
        std::env::remove_var("CORTEXDB_MODELS_DIR");
    }
}
