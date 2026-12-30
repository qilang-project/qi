package main
import ("fmt"; "strings")
func main(){ var b strings.Builder; for i:=0;i<10000000;i++{ if i%3==0 { b.WriteString("ab") } else { b.WriteString("cde") } }; s:=b.String(); fmt.Println(len(s), s[len(s)-1]) }
