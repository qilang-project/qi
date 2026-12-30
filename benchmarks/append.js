let s=""; for(let i=0;i<10000000;i++){ s+=i%3===0?"ab":"cde"; } console.log(`${s.length} ${s.charCodeAt(s.length-1)}`);
