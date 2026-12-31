#!/usr/bin/env bash
# Inject a synthetic clock into both rate controllers, independent of the kernel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/rate.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
export GOMODCACHE="$PWD/target/go-mod"
cat > "$work/internal/cc/trace_test.go" <<'GO'
package cc
import ("fmt"; "math"; "testing"; "time")
func TestWireTrace(t *testing.T) {
    c := NewRate(1452)
    for i:=0; i<17; i++ {
        rtt, ms := 40, i*50
        if i>=14 { rtt,ms = 45,12000+(i-14)*1000 }
        if i==16 { rtt=43 }
        now := time.UnixMilli(int64(ms))
        d := time.Duration(rtt)*time.Millisecond
        c.onAck(now,uint64(i+1)*40000,rateSample{rate:1e6,priorDelivered:uint64(i)*40000,
            rtt:d, sent:now.Add(-d)},0)
        fmt.Printf("sample %d %s %.3f %d\n",i,c.mode,c.pacingGain,c.cwnd())
        if i==5 { c.cycleIdx=7 } // align the randomized cruise offset
    }
    for i,q:=range [][3]time.Duration{{1,3,7},{8,5,1},{1,12,1},{1,6,7}} {
        b:=NewRate(1452)
        b.mode,b.cycleIdx=bbrProbeBW,4
        b.sentFrom,b.sentFor=time.UnixMilli(1000),60*time.Millisecond
        b.bw.update(1,1e6)
        for j,d:=range q{ b.seen[j]=true;b.thirds[j]=d*time.Millisecond }
        if i==3 {b.Gap(4*time.Millisecond)}
        b.giveWay(time.UnixMilli(1070))
        fmt.Printf("trend %d %d %.0f\n",i,b.cycleIdx,b.bw.get())
    }
    for scenario:=0; scenario<4; scenario++ {
        c:=NewRate(1452)
        for i:=0; i<24; i++ {
            now:=time.UnixMilli(int64(100*i))
            var q,back time.Duration
            if scenario==0 && i>0 {q=15*time.Millisecond}
            if scenario==1 {back=time.Duration(5*(i%5))*time.Millisecond}
            rate:=1e6
            if scenario==2 && i>=7 {rate*=math.Pow(1.4,float64(min(i,13)-6))}
            d:=40*time.Millisecond+q+back
            c.onAck(now,uint64(i+1)*40000,rateSample{rate:rate,priorDelivered:uint64(i)*40000,
                rtt:d,sent:now.Add(-d),out:d-back,queue:q,appLimited:scenario==3 && i<8},0)
            fmt.Printf("sample %d.%d %s %.3f %d %.0f\n",scenario,i,c.mode,c.pacingGain,c.cwnd(),c.bw.get())
            if c.mode==bbrProbeBW && c.cycles==1 {c.cycleIdx=7}
        }
    }
}
GO
(cd "$work"; go test -count=1 -v ./internal/cc -run '^TestWireTrace$') | grep -E '^(sample|trend) ' >"$work/go.trace"
cargo test --locked --lib controller::tests::full_cycle -- --nocapture | grep '^sample ' >"$work/rust.trace"
cargo test --locked --lib controller::queue::trends -- --nocapture | grep '^trend ' >>"$work/rust.trace"
cargo test --locked --lib controller::tests::feedback_trace -- --nocapture | grep '^sample ' >>"$work/rust.trace"
test "$(wc -l <"$work/go.trace")" -eq 117
diff -u "$work/go.trace" "$work/rust.trace"
cat "$work/rust.trace"
