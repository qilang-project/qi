fn main(){ let mut tot=0usize; for i in 0..3_000_000u64 { let s=format!("key{}", std::hint::black_box(i)); tot+=s.len(); } println!("{}",tot); }
