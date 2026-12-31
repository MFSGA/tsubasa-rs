#!/usr/bin/env bash
# Compare the repair budget against the same pinned module as check.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/budget.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cp src/adapt.rs "$work/budget.rs"
cat >>"$work/budget.rs" <<'RS'
fn main() {
    for k in [1, 4, 8, 16, 32, 64, 128] {
        for i in 0..=1000 {
            println!("{k} {i} {}", budget(i as f64 / 1000., k));
        }
    }
}
RS
export GOMODCACHE="$PWD/target/go-mod"
cd "$work"
mkdir cmd/budget
cat >cmd/budget/main.go <<'GO'
package main

import (
    "fmt"
    "github.com/AFK-in-RL/tsubasa/internal/fec"
)

func main() {
    for _, k := range []int{1, 4, 8, 16, 32, 64, 128} {
        for i := 0; i <= 1000; i++ {
            fmt.Println(k, i, fec.RepairsFor(float64(i)/1000, k, 0.001, 1, 16))
        }
    }
}
GO
rustc --edition=2024 -A dead_code -O budget.rs
./budget >rust.out
GOPROXY=${GOPROXY:-https://proxy.golang.org} go run -mod=readonly ./cmd/budget >go.out
diff -u go.out rust.out
echo "Matched $(wc -l <go.out) upstream repair budgets"
