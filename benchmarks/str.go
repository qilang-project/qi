package main
import ("fmt"; "strconv")
func main(){ tot:=0; for i:=0;i<3000000;i++{ s:="key"+strconv.Itoa(i); tot+=len(s) }; fmt.Println(tot) }
