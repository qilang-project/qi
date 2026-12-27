//! 认识哪些模型、装在哪、怎么装。目录与 CortexDB 共用，装过一次两边都能用。

use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Model {
    pub name: &'static str,
    pub alias: &'static str,
    repo: &'static str,
    revision: &'static str,
    pub dim: usize,
    pub lower: bool,
    /// 有的模型要被告知读到的是问题
    pub query_prefix: &'static str,
    /// 余弦低于它就不算答案
    pub floor: f64,
    files: &'static [Pinned],
}

/// 钉死大小与 SHA-256 的文件：镜像只需连得上，不必可信。
struct Pinned {
    name: &'static str,
    size: u64,
    sha256: &'static str,
}

const fn pin(name: &'static str, size: u64, sha256: &'static str) -> Pinned {
    Pinned { name, size, sha256 }
}

pub static MODELS: &[Model] = &[
    Model {
        name: "granite-embedding-107m-multilingual",
        alias: "multilingual",
        repo: "ibm-granite/granite-embedding-107m-multilingual",
        revision: "d6cffd338414d6a1c1f5decfad5fec62eebc90d5",
        dim: 384,
        lower: false,
        query_prefix: "",
        floor: 0.65,
        files: &[
            pin(
                "config.json",
                697,
                "aa3b6a5d1d6efeacdb844fb8ba773556463af2195003ad5e70a6f014d11be9cf",
            ),
            pin(
                "sentencepiece.bpe.model",
                5069051,
                "cfc8146abe2a0488e9e2a0c56de7952f7c11ab059eca145a0a727afce0db2865",
            ),
            pin(
                "model.safetensors",
                214000232,
                "ae6f20cc5dc433041118c900b652d87532e1335dade78c37765f0b94d1161283",
            ),
        ],
    },
    Model {
        name: "bge-small-en-v1.5",
        alias: "english",
        repo: "BAAI/bge-small-en-v1.5",
        revision: "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a",
        dim: 384,
        lower: true,
        query_prefix: "Represent this sentence for searching relevant passages: ",
        floor: 0.60,
        files: &[
            pin(
                "config.json",
                743,
                "094f8e891b932f2000c92cfc663bac4c62069f5d8af5b5278c4306aef3084750",
            ),
            pin(
                "vocab.txt",
                231508,
                "07eced375cec144d27c900241f3e339478dec958f92fddbc551f295c992038a3",
            ),
            pin(
                "model.safetensors",
                133466304,
                "3c9f31665447c8911517620762200d2245a2518d6e7208acc78cd9db317e21ad",
            ),
        ],
    },
];

/// 接受全名、别名或 `local://名@版本`。版本不同的向量不能混用，所以对不上就报错。
pub fn find(spec: &str) -> Result<&'static Model, String> {
    let bare = spec.strip_prefix("local://").unwrap_or(spec);
    let (name, revision) = bare.split_once('@').unwrap_or((bare, ""));
    let model = MODELS
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(name) || m.alias.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            let known: Vec<_> = MODELS.iter().map(|m| m.alias).collect();
            format!("没有内置模型「{name}」，可用：{}", known.join("、"))
        })?;
    if !revision.is_empty() && revision != model.revision {
        return Err(format!("{} 的版本不是 {revision}", model.name));
    }
    Ok(model)
}

fn root() -> Result<PathBuf, String> {
    match std::env::var("CORTEXDB_MODELS_DIR") {
        Ok(dir) if !dir.trim().is_empty() => Ok(dir.trim().into()),
        _ => dirs::home_dir()
            .map(|home| home.join(".cortexdb").join("models"))
            .ok_or_else(|| "找不到用户主目录，请设置 CORTEXDB_MODELS_DIR".into()),
    }
}

impl Model {
    /// 模型 + 确切版本，存向量时一并记下。
    pub fn url(&self) -> String {
        format!("local://{}@{}", self.name, self.revision)
    }

    pub fn dir(&self) -> Result<PathBuf, String> {
        Ok(root()?.join(self.name))
    }

    /// 装的时候验过哈希，这里只看大小。
    pub fn check_installed(&self, dir: &Path) -> Result<(), String> {
        for f in self.files {
            if fs::metadata(dir.join(f.name)).map(|m| m.len()).ok() != Some(f.size) {
                return Err(format!(
                    "模型 {} 还没装好（缺 {}），请先 本地嵌入.安装(\"{}\")",
                    self.name, f.name, self.alias
                ));
            }
        }
        Ok(())
    }

    /// 已装好且完好的文件不动，所以重装等于修复；下载中断会接着下。
    /// from 是已有这些文件的目录，用于不能联网的机器。
    pub fn install(&self, from: Option<&Path>) -> Result<(), String> {
        let dir = self.dir()?;
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // 同机多个进程同时安装时排队；后来者进来只需验一遍
        let lock = File::create(dir.join(".qi-install.lock")).map_err(|e| e.to_string())?;
        lock.lock().map_err(|e| e.to_string())?;
        for f in self.files {
            let path = dir.join(f.name);
            if f.verify(&path).is_ok() {
                continue;
            }
            let part = dir.join(format!("{}.qi-part", f.name));
            let fail = |e: String| format!("安装 {} 的 {}：{e}", self.name, f.name);
            match from {
                Some(from) => {
                    fs::copy(from.join(f.name), &part).map_err(|e| fail(e.to_string()))?;
                }
                None => {
                    let base = std::env::var("HF_ENDPOINT").unwrap_or_default();
                    let base = match base.trim().trim_end_matches('/') {
                        "" => "https://huggingface.co",
                        base => base,
                    };
                    let url = format!("{base}/{}/resolve/{}/{}", self.repo, self.revision, f.name);
                    download(&url, &part, f.size).map_err(fail)?;
                }
            }
            if let Err(e) = f.verify(&part) {
                let _ = fs::remove_file(&part);
                return Err(fail(e));
            }
            fs::rename(&part, &path).map_err(|e| fail(e.to_string()))?;
        }
        Ok(())
    }
}

impl Pinned {
    fn verify(&self, path: &Path) -> Result<(), String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        if size != self.size {
            return Err(format!("大小是 {size} 字节，应为 {}", self.size));
        }
        let mut hash = Sha256::new();
        let mut buf = vec![0; 1 << 18];
        loop {
            match file.read(&mut buf).map_err(|e| e.to_string())? {
                0 => break,
                n => hash.update(&buf[..n]),
            }
        }
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != self.sha256 {
            return Err("SHA-256 对不上".into());
        }
        Ok(())
    }
}

/// 断点续传。单次请求限时，超时后从已收到的位置接着要；连续 6 次一个字节都没来才放弃。
fn download(url: &str, part: &Path, size: u64) -> Result<(), String> {
    let client = crate::io::tls_client::build_http_client()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let mut fruitless = 0;
    loop {
        let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if have == size {
            return Ok(());
        }
        if have > size {
            fs::remove_file(part).map_err(|e| e.to_string())?;
            continue;
        }
        let error = match fetch(&client, url, part, have, size) {
            Ok(()) => "服务器提前结束".to_string(),
            Err(Fetch::Refused(e)) => return Err(e),
            Err(Fetch::Broken(e)) => e,
        };
        if fs::metadata(part).map(|m| m.len()).unwrap_or(0) > have {
            fruitless = 0;
            continue;
        }
        fruitless += 1;
        if fruitless == 6 {
            return Err(format!("{error}（已下载的部分保留）"));
        }
        std::thread::sleep(Duration::from_secs(1 << (fruitless - 1)));
    }
}

enum Fetch {
    /// 再问一次也一样
    Refused(String),
    Broken(String),
}

fn fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    part: &Path,
    have: u64,
    size: u64,
) -> Result<(), Fetch> {
    let broken = |e: &dyn std::fmt::Display| Fetch::Broken(e.to_string());
    let mut request = client.get(url);
    if have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
    }
    let mut response = request.send().map_err(|e| broken(&e))?;
    let status = response.status();
    if status.is_client_error() && status.as_u16() != 429 {
        return Err(Fetch::Refused(format!("{url} 返回 {status}")));
    }
    if !status.is_success() {
        return Err(Fetch::Broken(format!("{url} 返回 {status}")));
    }
    // 不认 Range 的服务器回 200 和整个文件，那就从头写
    let resumed = status.as_u16() == 206;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(part)
        .map_err(|e| Fetch::Refused(e.to_string()))?;
    let mut left = size - if resumed { have } else { 0 };
    let mut buf = vec![0; 1 << 18];
    while left > 0 {
        let n = response.read(&mut buf).map_err(|e| broken(&e))?;
        if n == 0 {
            break;
        }
        let n = n.min(usize::try_from(left).unwrap_or(n));
        file.write_all(&buf[..n])
            .map_err(|e| Fetch::Refused(e.to_string()))?;
        left -= n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// 每次连接只给 cut 字节就断开；ranges 为假时不认 Range。
    fn serve(body: &'static [u8], cut: usize, ranges: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut from = 0;
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap().to_lowercase();
                    if let Some(r) = line.strip_prefix("range: bytes=") {
                        from = r.trim_end_matches('-').parse().unwrap();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let status = if ranges && from > 0 { 206 } else { 200 };
                let rest = &body[if status == 206 { from } else { 0 }..];
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                );
                let _ = stream.write_all(&rest[..rest.len().min(cut)]);
            }
        });
        url
    }

    #[test]
    fn a_broken_download_goes_on_where_it_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        let body = b"0123456789abcdef";
        download(&serve(body, 5, true), &part, 16).unwrap();
        assert_eq!(fs::read(&part).unwrap(), body);
    }

    #[test]
    fn a_server_without_ranges_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        fs::write(&part, "xxxx").unwrap();
        let body = b"0123456789abcdef";
        download(&serve(body, 16, false), &part, 16).unwrap();
        assert_eq!(fs::read(&part).unwrap(), body);
    }
}
