const n=20000000; const c=new Float64Array(n+1); let k=0;
for(let i=2;i<=n;i++) if(c[i]===0){ k++; for(let j=i*i;j<=n;j+=i) c[j]=1; }
console.log(k);
