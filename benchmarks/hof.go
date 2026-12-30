package main
import "fmt"
func Map(a []int, f func(int) int) []int { o:=make([]int,0,len(a)); for _,x:=range a { o=append(o,f(x)) }; return o }
func Filter(a []int, f func(int) bool) []int { o:=[]int{}; for _,x:=range a { if f(x) { o=append(o,x) } }; return o }
func Reduce(a []int, p int, f func(int,int) int) int { for _,x:=range a { p=f(p,x) }; return p }
func main(){ a:=[]int{}; for i:=0;i<1000;i++{ a=append(a,i) }; tot:=0
	for r:=0;r<20000;r++{ tot+=Reduce(Filter(Map(a,func(x int) int { return x*3+r }),func(x int) bool { return x%2==0 }),0,func(p,x int) int { return p+x }) }
	fmt.Println(tot) }
