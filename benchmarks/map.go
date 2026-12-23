package main
import ("fmt"; "strconv")
func main(){ m:=map[string]int{}; for i:=0;i<1000000;i++{ m["k"+strconv.Itoa(i)]=i }
  s:=0; for i:=0;i<1000000;i++{ s+=m["k"+strconv.Itoa(i)] }; fmt.Println(s) }
