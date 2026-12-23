fn main(){ let n: usize = 20_000_000; let mut c = vec![0i64; n+1]; let mut k = 0i64;
  let mut i = 2; while i <= n { if c[i]==0 { k+=1; let mut j=i*i; while j<=n { c[j]=1; j+=i; } } i+=1; }
  println!("{}", k); }
