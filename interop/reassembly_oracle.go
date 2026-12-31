package main
import (
 "bytes"
 "fmt"
 "github.com/AFK-in-RL/tsubasa/internal/frame"
)
func main(){
 r:=frame.NewReassembler(8)
 for i,c:=range []struct{offset uint16; data string}{{2,"cde"},{2,"cde"},{0,"abc"}}{
   pl,e:=frame.BuildFrag(7,1,c.offset,5,[]byte(c.data),13+len(c.data))
   if e!=nil{panic(e)}
   f,e:=frame.Parse(pl);if e!=nil{panic(e)}
   out,ok:=r.Push(f)
   if i<2&&ok{panic("premature completion")}
   if i==2&&(!ok||!bytes.Equal(out,[]byte("abcde"))){panic("wrong reassembly")}
 }
 fmt.Println("GO_REASSEMBLY_MATCHES_RUST_INPUTS")
}
