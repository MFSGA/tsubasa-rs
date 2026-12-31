#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/resume.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat > "$work/internal/cc/careful_test.go" <<'GO'
package cc
import ("testing"; "fmt"; "time")
func TestRustResume(t *testing.T) {
 start := time.Now()
 i := 0
 for _,rate:=range []float64{2e6,8e6} {
 for _,ms:=range []int{19,20,40,80,81} {
 for _,more:=range []bool{false,true} {
 for _,scenario:=range [][4]float64{{},{0,0,.05},{0,0,.051},{0,.2,.2},{.2,0,.32},{0,0,0,1},{0,0,0,2}} {
    rtt:=time.Duration(ms)*time.Millisecond
    b:=NewRate(1452)
    b.crStart(Resume{Bandwidth:rate,MinRTT:40*time.Millisecond,Loss:scenario[0],Seen:scenario[1],More:more})
    show:=func(step int) {
        state:=[]string{"Fresh","Waiting","Trial","Validating","Done"}[b.cr.state]
        if state=="Done" {
            state=map[string]string{"not used: the round trip differs":"DifferentRtt",
                "not used: any path is taken to carry as much":"BelowInitial",
                "retreated":"Retreated","validated":"Validated"}[b.cr.outcome]
        }
        fmt.Printf("resume %d %d %s %.3f %d %.0f %.0f\n",i,step,state,b.pacingGain,b.cwnd(),b.bw.get(),b.pacingRate(rtt))
    }
    b.crCheck(start,100000)
    b.minRTT=rtt
    b.crCheck(start,b.initCwnd)
    show(0)
    b.crCheck(start,b.initCwnd+1)
    show(1)
    delayed:=start.Add(3*rtt)
    b.crCheck(delayed,100000)
    show(2)
    if b.sendPhase(false)==crPhase {
        b.cr.sent+=100000
        b.crRTT(rtt+rtt/2+time.Duration(9+scenario[3])*time.Millisecond)
        b.crFate(40000*(1-scenario[2]),40000*scenario[2])
        b.crCheck(delayed.Add(rtt),0)
        show(3)
        b.crFate(60000*(1-scenario[2]),60000*scenario[2])
        show(4)
    }
    i++
 }}}}
}
GO
(cd "$work" && go test -count=1 -run '^TestRustResume$' -v ./internal/cc) | grep '^resume ' >"$work/go.out"
cargo test --locked --lib controller::resume::tests::reference_trace -- --nocapture | grep '^resume ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 560
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 560 careful-resume states in 140 scenarios"
