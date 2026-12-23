fn main(){ let mut inn=0i64; for y in 0..1000 { let ci=y as f64*3.0/1000.0-1.5;
  for x in 0..1000 { let cr=x as f64*3.0/1000.0-2.0; let (mut zr,mut zi)=(0.0f64,0.0f64); let mut k=0;
    while k<100 && zr*zr+zi*zi<=4.0 { let t=zr*zr-zi*zi+cr; zi=2.0*zr*zi+ci; zr=t; k+=1; }
    if k==100 { inn+=1; } } } println!("{}",inn); }
