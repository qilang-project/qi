//! safetensors 权重：JSON 头（每个张量的类型、形状、位置）+ 原始数值。
//! 文件只映射不读入，同机多个进程共用一份内存。

use serde::Deserialize;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

pub struct Weights {
    data: &'static [u8],
    tensors: HashMap<String, Info>,
}

#[derive(Deserialize)]
struct Info {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [usize; 2],
}

/// 16 位数按需展开；32 位直接看映射内存。
pub enum Table {
    F32(&'static [f32]),
    F16(&'static [u8]),
    Bf16(&'static [u8]),
}

impl Weights {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: 模型文件装好后只会被整体改名替换，不会原地改写或截断
        let map =
            unsafe { memmap2::Mmap::map(&file) }.map_err(|e| format!("{}: {e}", path.display()))?;
        // 模型每个进程只开一次，用到进程结束
        let raw: &'static [u8] = Box::leak(Box::new(map));
        Self::parse(raw).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(raw: &'static [u8]) -> Result<Self, String> {
        let (len, rest) = raw
            .split_first_chunk::<8>()
            .ok_or("不是 safetensors 文件")?;
        let len = usize::try_from(u64::from_le_bytes(*len)).map_err(|e| e.to_string())?;
        let (head, data) = rest
            .split_at_checked(len)
            .ok_or("safetensors 头长度超出文件")?;
        let head: HashMap<String, serde_json::Value> =
            serde_json::from_slice(head).map_err(|e| format!("safetensors 头：{e}"))?;
        let mut tensors = HashMap::with_capacity(head.len());
        for (name, body) in head {
            if name == "__metadata__" {
                continue;
            }
            let info: Info =
                serde_json::from_value(body).map_err(|e| format!("张量 {name}：{e}"))?;
            if data
                .get(info.data_offsets[0]..info.data_offsets[1])
                .is_none()
            {
                return Err(format!("张量 {name} 超出文件"));
            }
            tensors.insert(name, info);
        }
        Ok(Self { data, tensors })
    }

    pub fn table(&self, name: &str, shape: &[usize]) -> Result<Table, String> {
        let t = self
            .tensors
            .get(name)
            .ok_or_else(|| format!("权重里没有张量 {name}"))?;
        if t.shape != shape {
            return Err(format!("张量 {name} 形状是 {:?}，应为 {shape:?}", t.shape));
        }
        let width = match t.dtype.as_str() {
            "F32" => 4,
            "F16" | "BF16" => 2,
            other => return Err(format!("张量 {name} 的类型 {other} 不支持")),
        };
        let bytes = &self.data[t.data_offsets[0]..t.data_offsets[1]];
        let want = shape
            .iter()
            .try_fold(width, |n: usize, d| n.checked_mul(*d))
            .ok_or_else(|| format!("张量 {name} 形状过大"))?;
        if bytes.len() != want {
            return Err(format!("张量 {name} 占 {} 字节，应为 {want}", bytes.len()));
        }
        Ok(match t.dtype.as_str() {
            "F16" => Table::F16(bytes),
            "BF16" => Table::Bf16(bytes),
            _ => Table::F32(view_f32(bytes)),
        })
    }

    /// 32 位权重直接用映射内存，16 位的展开一份。
    pub fn floats(&self, name: &str, shape: &[usize]) -> Result<Cow<'static, [f32]>, String> {
        let table = self.table(name, shape)?;
        if let Table::F32(v) = table {
            return Ok(Cow::Borrowed(v));
        }
        let mut out = vec![0.0; shape.iter().product()];
        table.copy_to(0, &mut out);
        Ok(Cow::Owned(out))
    }
}

impl Table {
    /// 从第 start 个数起填满 dst。
    pub fn copy_to(&self, start: usize, dst: &mut [f32]) {
        let n = dst.len();
        let halves = |b: &'static [u8]| b[2 * start..2 * (start + n)].as_chunks::<2>().0;
        match self {
            Table::F32(v) => dst.copy_from_slice(&v[start..start + n]),
            Table::Bf16(b) => {
                for (d, h) in dst.iter_mut().zip(halves(b)) {
                    *d = f32::from_bits((u16::from_le_bytes(*h) as u32) << 16);
                }
            }
            Table::F16(b) => {
                for (d, h) in dst.iter_mut().zip(halves(b)) {
                    *d = half_to_f32(u16::from_le_bytes(*h));
                }
            }
        }
    }
}

/// 发布目标全是小端；映射没对齐时才复制。
fn view_f32(bytes: &'static [u8]) -> &'static [f32] {
    // SAFETY: 任意位模式都是合法 f32；align_to 保证中段对齐
    let (head, mid, tail) = unsafe { bytes.align_to::<f32>() };
    if head.is_empty() && tail.is_empty() {
        return mid;
    }
    let copied: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    Box::leak(copied.into_boxed_slice())
}

fn half_to_f32(h: u16) -> f32 {
    let h = h as u32;
    let (sign, exp, frac) = ((h & 0x8000) << 16, (h >> 10) & 0x1f, h & 0x3ff);
    match exp {
        0x1f => f32::from_bits(sign | 0xff << 23 | frac << 13),
        0 => f32::from_bits(sign | (frac as f32 / (1u32 << 24) as f32).to_bits()),
        _ => f32::from_bits(sign | (exp + 112) << 23 | frac << 13),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_precision_covers_every_kind_of_number() {
        for (bits, want) in [
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x0001, 1.0 / 16_777_216.0),
            (0x8000, -0.0),
            (0x7c00, f32::INFINITY),
        ] {
            assert_eq!(half_to_f32(bits).to_bits(), f32::to_bits(want));
        }
        assert!(half_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn damaged_files_are_refused() {
        for raw in [
            &b""[..],
            b"\xff\xff\xff\xff\xff\xff\xff\xff{}",
            b"\x02\0\0\0\0\0\0\0[]",
        ] {
            assert!(Weights::parse(Vec::leak(raw.to_vec())).is_err());
        }
        let head = br#"{"a":{"dtype":"F32","shape":[2],"data_offsets":[0,99]}}"#;
        let mut raw = (head.len() as u64).to_le_bytes().to_vec();
        raw.extend_from_slice(head);
        assert!(Weights::parse(Vec::leak(raw)).is_err());
    }
}
