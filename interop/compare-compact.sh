#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/compact.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import (
    "fmt"
    "testing"
)
func TestRustCompact(t *testing.T) {
    data:=[]byte{0x80,0,0xff,0x1a,0x08,0x34,0x00}
    for _,id:=range []uint64{1,127,128,65536} {
        for _,off:=range []uint64{0,127,128,16383,16384,1<<32,1<<58} {
            for _,fin:=range []bool{false,true} {
                for _,index:=range []int{0,1,127,128,255} {
                    for _,compact:=range []bool{false,true} {
                        back:=uint64(index*4+3)
                        var b []byte
                        if compact {
                            b=appendLast(b,id,off,fin)
                            b=endLast(append(b,data...),0,index,false,back)
                        } else {
                            b=appendStreamHeader(b,id,off,uint64(len(data)),fin)
                            b=appendMember(append(b,data...),index,false,back)
                        }
                        fmt.Printf("member %x\n",b)
                    }
                }
            }
        }
    }
    for _,k:=range []int{1,64,128,256} {
        for _,back:=range []uint64{1024,65536,1<<24-1,1<<24} {
            for _,r:=range []int{0,1,255,256,65535,65536} {
                for _,whole:=range []bool{false,true} {
                    for _,compact:=range []bool{false,true} {
                        var b []byte
                        if compact && back<1<<24 && r<1<<16 {
                            b=appendLastRepair(nil,back,1023,k,false,whole,r,data)
                        } else {
                            b=appendRepair(nil,1<<33,1023,k,false,whole,r,data)
                        }
                        fmt.Printf("symbol %x\n",b)
                    }
                }
            }
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRustCompact$' -v ./internal/stream) | grep -E '^(member|symbol) ' >"$work/go.out"
cargo test --locked --lib streams::wire::compact_trace -- --nocapture | grep -E '^(member|symbol) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 944
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 560 member encodings and 384 compact and fallback repair encodings"
