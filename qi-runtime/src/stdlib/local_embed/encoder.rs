//! BERT / XLM-RoBERTa 编码器前向。矩阵乘走 标准库.张量 的后端（macOS Accelerate，
//! 其它平台 matrixmultiply）。

use super::weights::{Table, Weights};
use crate::stdlib::tensor::sgemm;
use serde::Deserialize;
use std::borrow::Cow;
use std::path::Path;
use std::sync::OnceLock;

type Floats = Cow<'static, [f32]>;

pub struct Encoder {
    words: Table,
    positions: Table,
    first_pos: usize,
    segment: Floats,
    norm: Norm,
    layers: Vec<Layer>,
    pub dim: usize,
    heads: usize,
    vocab: usize,
    pub max_tokens: usize,
}

struct Layer {
    query: Linear,
    key: Linear,
    value: Linear,
    attended: Linear,
    attended_norm: Norm,
    widen: Linear,
    narrow: Linear,
    out_norm: Norm,
}

#[derive(Deserialize)]
struct Config {
    model_type: String,
    hidden_size: usize,
    num_hidden_layers: usize,
    num_attention_heads: usize,
    intermediate_size: usize,
    max_position_embeddings: usize,
    vocab_size: usize,
    type_vocab_size: usize,
    layer_norm_eps: f64,
    hidden_act: String,
    #[serde(default)]
    position_embedding_type: Option<String>,
}

impl Config {
    fn check(&self) -> Result<(), String> {
        let min_positions = match self.model_type.as_str() {
            "bert" => 2,
            "xlm-roberta" => 4,
            other => return Err(format!("不支持的模型类型 {other}")),
        };
        if self.hidden_act != "gelu" {
            return Err(format!("不支持的激活函数 {}", self.hidden_act));
        }
        if self
            .position_embedding_type
            .as_deref()
            .is_some_and(|p| p != "absolute")
        {
            return Err("只支持 absolute 位置编码".into());
        }
        let sizes = [
            self.hidden_size,
            self.num_hidden_layers,
            self.num_attention_heads,
            self.intermediate_size,
            self.vocab_size,
            self.type_vocab_size,
        ];
        if sizes.contains(&0)
            || self.max_position_embeddings < min_positions
            || !self.hidden_size.is_multiple_of(self.num_attention_heads)
            || !(0.0..1.0).contains(&self.layer_norm_eps)
        {
            return Err("网络尺寸不合法".into());
        }
        Ok(())
    }
}

impl Encoder {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let body =
            std::fs::read(dir.join("config.json")).map_err(|e| format!("config.json: {e}"))?;
        let c: Config = serde_json::from_slice(&body).map_err(|e| format!("config.json: {e}"))?;
        c.check().map_err(|e| format!("config.json: {e}"))?;
        let w = Weights::open(&dir.join("model.safetensors"))?;
        let (dim, wide) = (c.hidden_size, c.intermediate_size);
        let linear = |name: String, input, output| Linear::load(&w, &name, input, output);
        let norm = |name: String| Norm::load(&w, &name, dim, c.layer_norm_eps);
        let segments = w.floats(
            "embeddings.token_type_embeddings.weight",
            &[c.type_vocab_size, dim],
        )?;
        let layers = (0..c.num_hidden_layers)
            .map(|i| {
                let at = |part: &str| format!("encoder.layer.{i}.{part}");
                Ok(Layer {
                    query: linear(at("attention.self.query"), dim, dim)?,
                    key: linear(at("attention.self.key"), dim, dim)?,
                    value: linear(at("attention.self.value"), dim, dim)?,
                    attended: linear(at("attention.output.dense"), dim, dim)?,
                    attended_norm: norm(at("attention.output.LayerNorm"))?,
                    widen: linear(at("intermediate.dense"), dim, wide)?,
                    narrow: linear(at("output.dense"), wide, dim)?,
                    out_norm: norm(at("output.LayerNorm"))?,
                })
            })
            .collect::<Result<_, String>>()?;
        // RoBERTa 的位置从填充编号(1)之后数起
        let first_pos = if c.model_type == "xlm-roberta" { 2 } else { 0 };
        Ok(Self {
            words: w.table("embeddings.word_embeddings.weight", &[c.vocab_size, dim])?,
            positions: w.table(
                "embeddings.position_embeddings.weight",
                &[c.max_position_embeddings, dim],
            )?,
            first_pos,
            segment: segments[..dim].to_vec().into(),
            norm: norm("embeddings.LayerNorm".into())?,
            layers,
            dim,
            heads: c.num_attention_heads,
            vocab: c.vocab_size,
            max_tokens: c.max_position_embeddings - first_pos,
        })
    }

    /// 每个词片一行、每行 dim 个数。
    pub fn run(&self, ids: &[u32]) -> Vec<f32> {
        let (n, d) = (ids.len(), self.dim);
        let mut x = vec![0.0; n * d];
        let mut pos = vec![0.0; d];
        for (i, (row, id)) in x.chunks_exact_mut(d).zip(ids).enumerate() {
            let id = *id as usize;
            self.words
                .copy_to(if id < self.vocab { id * d } else { 0 }, row);
            self.positions.copy_to((self.first_pos + i) * d, &mut pos);
            add(row, &pos);
            add(row, &self.segment);
        }
        self.norm.apply(&mut x);
        for l in &self.layers {
            let mixed = self.attend(&l.query.run(&x), &l.key.run(&x), &l.value.run(&x), n);
            add(&mut x, &l.attended.run(&mixed));
            l.attended_norm.apply(&mut x);
            let mut wide = l.widen.run(&x);
            gelu(&mut wide);
            add(&mut x, &l.narrow.run(&wide));
            l.out_norm.apply(&mut x);
        }
        x
    }

    /// 逐头注意力：每个头是 q/k/v 里相邻的 size 列，按行宽 d 跨步取。
    fn attend(&self, q: &[f32], k: &[f32], v: &[f32], n: usize) -> Vec<f32> {
        let (d, size) = (self.dim, self.dim / self.heads);
        let scale = 1.0 / (size as f32).sqrt();
        let mut out = vec![0.0; n * d];
        let (mut share, mut mixed) = (vec![0.0; n * n], vec![0.0; n * size]);
        for at in (0..d).step_by(size) {
            let dst = share.as_mut_ptr();
            sgemm(n, n, size, &q[at..], d, false, &k[at..], d, true, dst);
            for row in share.chunks_exact_mut(n) {
                softmax(row, scale);
            }
            let dst = mixed.as_mut_ptr();
            sgemm(n, size, n, &share, n, false, &v[at..], d, false, dst);
            for (to, from) in out.chunks_exact_mut(d).zip(mixed.chunks_exact(size)) {
                to[at..at + size].copy_from_slice(from);
            }
        }
        out
    }
}

struct Linear {
    w: Floats,
    b: Floats,
    input: usize,
    output: usize,
}

impl Linear {
    fn load(w: &Weights, name: &str, input: usize, output: usize) -> Result<Self, String> {
        Ok(Self {
            w: w.floats(&format!("{name}.weight"), &[output, input])?,
            b: w.floats(&format!("{name}.bias"), &[output])?,
            input,
            output,
        })
    }

    /// x·Wᵀ + b
    fn run(&self, x: &[f32]) -> Vec<f32> {
        let (i, o) = (self.input, self.output);
        let rows = x.len() / i;
        let mut y = vec![0.0; rows * o];
        sgemm(rows, o, i, x, i, false, &self.w, i, true, y.as_mut_ptr());
        for row in y.chunks_exact_mut(o) {
            add(row, &self.b);
        }
        y
    }
}

struct Norm {
    gain: Floats,
    bias: Floats,
    eps: f64,
}

impl Norm {
    fn load(w: &Weights, name: &str, dim: usize, eps: f64) -> Result<Self, String> {
        Ok(Self {
            gain: w.floats(&format!("{name}.weight"), &[dim])?,
            bias: w.floats(&format!("{name}.bias"), &[dim])?,
            eps,
        })
    }

    fn apply(&self, x: &mut [f32]) {
        let d = self.gain.len();
        for row in x.chunks_exact_mut(d) {
            let mean = row.iter().map(|a| *a as f64).sum::<f64>() / d as f64;
            let var = row.iter().map(|a| (*a as f64 - mean).powi(2)).sum::<f64>() / d as f64;
            let (mean, scale) = (mean as f32, (1.0 / (var + self.eps).sqrt()) as f32);
            for ((a, gain), bias) in row.iter_mut().zip(&*self.gain).zip(&*self.bias) {
                *a = (*a - mean) * scale * gain + bias;
            }
        }
    }
}

pub fn add(y: &mut [f32], x: &[f32]) {
    for (y, x) in y.iter_mut().zip(x) {
        *y += x;
    }
}

fn softmax(row: &mut [f32], scale: f32) {
    let top = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.0;
    for v in row.iter_mut() {
        *v = ((*v - top) * scale).exp();
        sum += *v;
    }
    for v in row {
        *v /= sum;
    }
}

/// x·Φ(x)。[-8, 8] 查表加线性插值，误差小于 2e-7；表外就是 0 或 x 本身。
fn gelu(x: &mut [f32]) {
    const REACH: f32 = 8.0;
    const STEP: f32 = 1024.0;
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        (0..=16 * 1024 + 1)
            .map(|i| {
                let x = i as f64 / STEP as f64 - REACH as f64;
                (0.5 * x * (1.0 + libm::erf(x / std::f64::consts::SQRT_2))) as f32
            })
            .collect()
    });
    for v in x {
        if *v <= -REACH {
            *v = 0.0;
        } else if *v < REACH {
            let f = (*v + REACH) * STEP;
            let k = f as usize;
            *v = table[k] + (table[k + 1] - table[k]) * (f - k as f32);
        }
    }
}
