#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/paths.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat > "$work/link/selection_test.go" <<'GO'
package link
import ("testing"; "fmt"; "time")
func TestRustSelection(t *testing.T) {
 for n:=0;n<2048;n++ {
    var paths []candidate
    var active []uint8
    for i:=0;i<4;i++ {
        k:=(n+1)*(i+11)
        delay:=time.Duration(k*7%81-40)*time.Millisecond
        paths=append(paths,candidate{id:uint8(i), known:k%5!=0, dead:k%17==1,
            judged:k%3!=1,onTrust:k%11==3, filling:k%17==4,
            loss:float64(k*11%23)/100, n:[]float64{60,110,800,1600}[k%4],
            rtt:delay,most:delay+time.Duration(k%7)*2*time.Millisecond})
        if n>=512 {
            paths[i].paired=true
            for j:=0;j<4;j++ {
                u:=k+47*j+n/9
                paths[i].since[j].loss=float64(u*17%33)/100
                paths[i].since[j].n=[]float64{0,20,60,120,800,1550}[u%6]
            }
        }
        if n & (1<<i) != 0 || i==0 {active=append(active,uint8(i))}
    }
    for carry:=0;carry<=3;carry++ {
        ps:=pathSet{load:float64(n%5)/100}
        ps.steady.Store(uint32(n%4))
        next:=choose(paths,active,carry,ps.load)
        ps.steadyLocked(paths,next)
        mask:=0
        for _,id:=range next {mask|=1<<id}
        fmt.Println("paths",n,carry,mask,ps.steady.Load())
    }
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestRustSelection$' -v ./link) | grep '^paths ' >"$work/go.out"
cargo test --locked --lib routes::select::selection_trace -- --nocapture | grep '^paths ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 8192
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 8,192 path sets and steady path decisions"
