package main
import "fmt"
func main(){ n:=20000000; c:=make([]int64,n+1); k:=0
  for i:=2;i<=n;i++{ if c[i]==0 { k++; for j:=i*i;j<=n;j+=i { c[j]=1 } } }
  fmt.Println(k) }
