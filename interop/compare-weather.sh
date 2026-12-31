#!/usr/bin/env bash
# Compare standing queues and congestion-induced loss against a pinned Go checkout.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/line.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
export GOMODCACHE="$PWD/target/go-mod"
cat > "$work/link/line_trace_test.go" <<'GO'
package link
import ("fmt"; "testing"; "time"; "math")
func TestLineTrace(t *testing.T) {
    var p fates
    now:=time.Unix(1,0)
    var bits [2]uint64
    for i:=uint64(1); i<=2048; i++{
        for n:=(i-1)*23+1; n<=i*23; n++{
            gap:=n*313%500+1
            if n%7==0 {gap=4700}
            now=now.Add(time.Duration(gap)*time.Microsecond)
            p.went(n,now)
            lost:=false
            switch i/64%4 {
            case 0: lost=n%127==10
            case 1: lost=n%7!=0 && n%3==0
            case 2: lost=n%71<12
            }
            bits[1]=(bits[1]<<1)|(bits[0]>>63)
            bits[0]<<=1
            if !lost {bits[0]++}
        }
        if i%151==0 {p.pass()}
        high:=p.sent
        if i%137==0 {high=23}
        seen:=bits
        if i%61==0 {seen=[2]uint64{}}
        p.told(high,seen,time.Duration(i*191%6900)*time.Microsecond,now)
        line,n:=p.weather()
        fmt.Println("line", i, p.judged, int64(math.Round(line.loss*1e7)), int64(math.Round(line.clump*1e6)),line.full,int64(math.Round(n*1e5)))
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestLineTrace$' -v ./link) |grep '^line ' >"$work/go.out"
cargo test --locked --lib along::weather::tests::line_trace -- --nocapture | grep '^line ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 2048
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 2,048 path loss, dispersion, standing queue and sample estimates"
cat >> "$work/link/line_trace_test.go" <<'GO'
func TestPlanTrace(t *testing.T) {
    l:=&Link{along:&along{}}
    l.ps.active.Store(&[]uint8{})
    a:=l.along
    now:=time.Unix(1,0)
    for i:=0;i<8192;i++{
        us:=1
        if i<1024 {
            us=[]int{1,20,43,182,744,1430,2300,5700}[i/128]+i*17%41
        } else if i>=6144 {
            us=[]int{8000,0,32000,20000,40000,60000,1,2000}[i%8]
        }
        now=now.Add(time.Duration(us)*time.Microsecond)
        a.gap=max(min(now.Sub(a.last),alongLater),a.gap-a.gap/16)
        a.last=now
        a.sent.Add([]byte{1,0,0,0,0,0,0},now)
        l.sizeAlong(now)
        fmt.Println("plan",i,a.wait().Nanoseconds(),int64(math.Round(a.run*1e6)),int64(math.Round(a.share*1e8)),int64(math.Round(a.reads*1e6)))
    }
}
GO
cat > "$work/internal/fec/thin_trace_test.go" <<'GO'
package fec
import ("fmt";"testing")
func TestThinTrace(t *testing.T){
    for i:=0;i<8192;i++{
        most:=min(i+1,keepMost)
        fmt.Println("thin",i,howFor(1+i*1011%most,most,float64(i*113%2201)/1000,float64(i*7%321)/10))
    }
}
GO
(cd "$work" && go test -count=1 -run '^Test(Plan|Thin)Trace$' -v ./link ./internal/fec) |grep -E '^(plan|thin) ' | sort >"$work/go.out"
cargo test --locked --lib along::plan::tests::plan_trace -- --nocapture | grep -E '^(plan|thin) ' | sort >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 16384
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 8,192 sliding-window budgets and 8,192 repair memberships"
