const a=Array.from({length:1000},(_,i)=>i); let tot=0; for(let r=0;r<20000;r++){ tot+=a.map(x=>x*3+r).filter(x=>x%2===0).reduce((p,x)=>p+x,0); } console.log(tot);
