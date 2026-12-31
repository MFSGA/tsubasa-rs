#!/usr/bin/env bash
# Compare every coded byte and verify reconstruction before reporting timings.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="${GOMODCACHE:-$PWD/target/go-mod}"
work=$(mktemp -d "$PWD/target/recovery.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
cat >"$work/internal/fec/recovery_test.go" <<'GO'
package fec
import ("testing";"time";"fmt";"os";"bytes")
func TestRecoveryComparison(t *testing.T) {
 out,err:=os.Create(os.Getenv("SYMBOLS"))
 if err!=nil { t.Fatal(err) }
 defer out.Close()
 for _,cut:=range []int{1,2}{
    var all [][]byte
    for i:=0;i<256;i++ {
        p:=make([]byte,1400-i%11)
        for j:=range p { p[j]=byte(j*19+i*43+j/17) }
        n:=(len(p)+cut-1)/cut
        for len(p)>0 { k:=min(n,len(p));all=append(all,p[:k:k]);p=p[k:] }
    }
    for _,lost:=range []int{1,16,64,128,256}{
        count:=lost*cut+1
        for run:=0;run<=5;run++{
            have:=append([][]byte{},all...)
            clear(have[:lost*cut])
            start:=time.Now()
            b:=NewBlock(all)
            reps:=b.Repairs(0,count)
            enc:=time.Since(start)
            if run==0 {for _,r:=range reps { if _,err:=out.Write(r.Coded);err!=nil{ t.Fatal(err) } }}
            done:=0
            start=time.Now()
            ok:=Rebuild(have,reps,b.E(),func(i int,data []byte) {
                if i!=done || !bytes.Equal(data,all[i]) { t.Fatal("recovered bytes") }
                done++
            })
            dec:=time.Since(start)
            b.Release()
            if !ok || done!=lost*cut {t.Fatal("incomplete",cut,lost,done)}
            if run>0 {fmt.Printf("bench Go,%d,%d,%d,%d,%d,%d\n",run,cut,lost,count,enc,dec)}
        }
    }
 }
}
GO
(cd "$work"; SYMBOLS="$work/go.bin" go test -v -count=1 -run '^TestRecoveryComparison$' ./internal/fec) >"$work/go.log" || { tail "$work/go.log"; exit 1; }
# The single-threaded libtest formatter prefixes the first measured line
# with the test name. Only one test matches, even on a single pinned core.
SYMBOLS="$work/rust.bin" cargo test --release --locked --lib "$@" streams::stripe::recovery_trace -- --ignored --nocapture --test-threads=2 >"$work/rust.log"
cmp "$work/go.bin" "$work/rust.bin"
echo "Matched $(wc -c <"$work/go.bin") coded bytes for 10 patterns" >&2
echo "implementation,run,parts,lost,repairs,encode_ns,decode_ns"
for impl in go rust; do
    test "$(grep -c '^bench ' "$work/$impl.log")" -eq 50
    sed -n 's/^bench //p' "$work/$impl.log"
done
