fn main(){ let mut s=String::new(); for i in 0..10_000_000u64 { if i%3==0 { s+="ab" } else { s+="cde" } } println!("{} {}",s.len(),s.as_bytes()[s.len()-1]); }
