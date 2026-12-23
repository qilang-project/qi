let inn=0; for(let y=0;y<1000;y++){ const ci=y*3.0/1000.0-1.5;
  for(let x=0;x<1000;x++){ const cr=x*3.0/1000.0-2.0; let zr=0,zi=0,k=0;
    while(k<100 && zr*zr+zi*zi<=4.0){ const t=zr*zr-zi*zi+cr; zi=2.0*zr*zi+ci; zr=t; k++; }
    if(k===100) inn++; } } console.log(inn);
