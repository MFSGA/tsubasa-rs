#!/usr/bin/env bash
# Feed the exact jittered grid used by Go to the Rust state machine.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/surveys.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/calib/trace_test.go" <<'GO'
package calib
import (
    "context"
    "fmt"
    "math/rand/v2"
    "slices"
    "testing"
    "time"
    "github.com/AFK-in-RL/tsubasa/internal/frame"
)
func received(i,round,n,count int) int {
    switch i%12 {
    case 1: if n>1273 {return 0}
    case 2: if n>=393 && n<=536 {return 0}
    case 3: if n>=393 && n<=536 || n>1273 {return 0}
    case 4: if n>=304 && n<=403 || n>=560 && n<=762 || n>1206 {return 0}
    case 5: if round==1 && n>180 || round%4==2 {return 0}; return 1
    case 6: return 0
    case 7: if round>1 {return 0}
    case 8: if n<=190 || n>983 {return 0}
    case 9: if round%3==1 || n>1061 {return 0}; return max(1,count/2)
    case 10: if n>=412 && n<=552 {return 0}; return 1
    case 11: if round%7!=1 || n>365 {return 0}; return 1
    }
    return count
}
func TestSurveyTrace(t *testing.T) {
    for i:=0;i<60;i++{
        most:=[]int{1452,1300,1384,2048,508}[i/12]
        var c *Calibrator
        requests,total,got:=0,0,0
        c=New(Settings{MaxWire:most,RoundTimeout:time.Nanosecond},func(gen uint32,specs []frame.ProbeSpec)error{
            requests++
            if requests==1 {
                var grid []int
                for _,s:=range specs {grid=append(grid,int(s.Size))}
                slices.Sort(grid)
                fmt.Print("grid ",i," ",most)
                for _,n:=range grid{fmt.Print(" ",n)}
                fmt.Println()
            }
            for _,s:=range specs{
                n,count:=int(s.Size),int(s.Count)
                total+=count
                for range received(i,requests,n,count) {
                    c.OnProbe(gen,n)
                    got++
                }
            }
            return nil
        },nil)
        c.rng=rand.New(rand.NewPCG(1234,uint64(i+1)))
        win,ok:=c.Calibrate(context.Background())
        largest:=0
        if ok {largest,ok=c.discoverMTU(context.Background(),win)}
        if !ok {win.Lo,win.Hi,largest=0,0,0}
        fmt.Println("survey",i,win.Lo,win.Hi,largest,requests,total,got)
    }
}
GO
(cd "$work" && go test -count=1 -v -run '^TestSurveyTrace$' ./internal/calib) >"$work/trace"
grep '^grid ' "$work/trace" >"$work/grid"
grep '^survey ' "$work/trace" >"$work/go.out"
TSUBASA_SURVEY_GRIDS="$work/grid" cargo test --locked --lib survey_trace -- --nocapture | grep '^survey ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 60
diff -u "$work/go.out" "$work/rust.out"
awk '{rounds+=$6;sent+=$7;got+=$8} END {print "Matched",NR,"surveys,",rounds,"requests,",sent,"probes and",got,"replies"}' "$work/go.out"
cat >"$work/link/shape_trace_test.go" <<'GO'
package link
import (
    "fmt"
    "testing"
    "github.com/AFK-in-RL/tsubasa/sizing"
)
func TestShapeTrace(t *testing.T) {
    for _,v:=range [][3]int{{0,0,1452},{393,536,1273},{1250,1452,1452},{380,384,508},{790,799,800},{1210,1452,1273}}{
        for _,h:=range [][2]int{{24,4},{28,7},{31,7},{28,4},{24,2}}{
            p:=sizing.Params{Overhead:h[0],DataHdr:7,FragHdr:13,MaxWire:v[2],Win:sizing.Window{Lo:v[0],Hi:v[1]}}
            for j:=0;j<=1502;j++{
                n:=j
                if j>1500 {n=[]int{4096,65507}[j-1501]}
                chunks,short,err:=planned(nil,p,h[1],n)
                if err!=nil {t.Fatal(err)}
                header:=7
                if short {header=h[1]}
                if chunks[0].Frag {header=13}
                fmt.Println("shape",n,len(chunks),header,h[0]+chunks[0].PadTo,h[0]+chunks[len(chunks)-1].PadTo)
            }
        }
    }
}
GO
(cd "$work" && go test -count=1 -v -run '^TestShapeTrace$' ./link) | grep '^shape ' >"$work/go.out"
TSUBASA_SHAPE_TRACE=1 cargo test --locked --lib shape_trace -- --nocapture | grep '^shape ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 45090
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 45,090 length, header and fragmentation plans"
