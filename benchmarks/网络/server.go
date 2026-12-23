package main
import "net/http"
func main(){ http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request){ w.Write([]byte("ok")) }); http.ListenAndServe("127.0.0.1:6791", nil) }
