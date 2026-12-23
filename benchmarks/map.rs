use std::collections::HashMap;
fn main(){ let mut m=HashMap::new(); for i in 0..1_000_000i64 { m.insert(format!("k{}",i), i); }
  let mut s=0i64; for i in 0..1_000_000i64 { s+=m[&format!("k{}",i)]; } println!("{}",s); }
