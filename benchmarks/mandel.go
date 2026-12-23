package main
import "fmt"
func main(){ in:=0; for y:=0;y<1000;y++{ ci:=float64(y)*3.0/1000.0-1.5
  for x:=0;x<1000;x++{ cr:=float64(x)*3.0/1000.0-2.0; zr,zi:=0.0,0.0; k:=0
    for k<100 && zr*zr+zi*zi<=4.0 { t:=zr*zr-zi*zi+cr; zi=2.0*zr*zi+ci; zr=t; k++ }
    if k==100 { in++ } } }; fmt.Println(in) }
