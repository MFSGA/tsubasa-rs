package main
import (
 "bytes"
 "encoding/hex"
 "fmt"
 "github.com/AFK-in-RL/tsubasa/internal/frame"
)
func main(){
 d,e:=frame.BuildData([]byte("abc"),0x01020304,10); if e!=nil {panic(e)}
 f,e:=frame.BuildFrag(1,9,2,5,[]byte{3,4,5},16); if e!=nil {panic(e)}
 fmt.Printf("GO_DATA=%x\nGO_FRAG=%x\n",d,f)
 for _,v:=range []struct{raw string; payload []byte; seq uint32}{
   {"01000301020304616263",[]byte("abc"),0x01020304},
   {"02000100000009000200050003030405",[]byte{3,4,5},9},
 } {
   b,e:=hex.DecodeString(v.raw);if e!=nil {panic(e)}
   parsed,e:=frame.Parse(b);if e!=nil{panic(e)}
   if !bytes.Equal(parsed.Data,v.payload)||parsed.Seq!=v.seq{panic("decoded fields mismatch")}
 }
 fmt.Println("GO_PARSE_RUST_FIXTURES_OK")
}
