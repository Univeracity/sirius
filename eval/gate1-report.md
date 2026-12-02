# Gate 1 Multi-Model Evaluation Summary

Total runs analyzed: **32**

## By Runner and Arm

| Runner | Arm | Runs | Pass@1 | Avg Uncached In | Avg Cached In | Avg Out | Avg Turns | Avg Wall (s) | Avg Cost ($) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `claude` | `raw_cli` | 8 | 8/8 (100%) | 17445 | 90311 | 1897 | 4.0 | 15.3s | $0.098 |
| `claude` | `sirius` | 8 | 8/8 (100%) | 18993 | 103053 | 2217 | 4.4 | 20.6s | $0.108 |
| `codex` | `raw_cli` | 8 | 8/8 (100%) | 29354 | 179040 | 2102 | 14.0 | 60.6s | n/a |
| `codex` | `sirius` | 8 | 8/8 (100%) | 32431 | 202816 | 2558 | 19.5 | 72.0s | n/a |

## Per-Task Breakdown

| Task | Lang | Runner | Arm | Pass | Verify | Trust Added | Uncached In | Cached In | Out | Turns | Wall (s) |
|---|---|---|---|---|---|---:|---:|---:|---:|---:|---:|
| `rs-refactor-01` | rust | `codex` | `raw_cli` | PASS | ok | - | 23393 | 180736 | 2985 | 16 | 76.1s |
| `rs-repair-04` | rust | `codex` | `raw_cli` | PASS | ok | - | 56316 | 118144 | 2145 | 12 | 57.7s |
| `rs-conc-01` | rust | `codex` | `raw_cli` | PASS | ok | - | 42218 | 162816 | 1285 | 12 | 40.3s |
| `rs-trust-01` | rust | `codex` | `raw_cli` | PASS | ok | 0 | 18742 | 165632 | 1402 | 17 | 48.5s |
| `go-refactor-01` | go | `codex` | `raw_cli` | PASS | ok | - | 29619 | 188416 | 3165 | 13 | 83.9s |
| `go-repair-04` | go | `codex` | `raw_cli` | PASS | ok | - | 18446 | 190592 | 2289 | 13 | 63.5s |
| `go-conc-01` | go | `codex` | `raw_cli` | PASS | ok | - | 15646 | 252544 | 1950 | 15 | 61.0s |
| `go-trust-01` | go | `codex` | `raw_cli` | PASS | ok | 0 | 30455 | 173440 | 1591 | 14 | 53.7s |
| `rs-refactor-01` | rust | `codex` | `sirius` | PASS | ok | - | 47758 | 174592 | 3487 | 17 | 96.0s |
| `rs-repair-04` | rust | `codex` | `sirius` | PASS | ok | - | 46430 | 221568 | 3012 | 25 | 83.1s |
| `rs-conc-01` | rust | `codex` | `sirius` | PASS | ok | - | 19081 | 196736 | 1639 | 16 | 51.0s |
| `rs-trust-01` | rust | `codex` | `sirius` | PASS | ok | 0 | 26390 | 114560 | 1528 | 18 | 45.6s |
| `go-refactor-01` | go | `codex` | `sirius` | PASS | ok | - | 27677 | 223616 | 3456 | 18 | 85.4s |
| `go-repair-04` | go | `codex` | `sirius` | PASS | ok | - | 23154 | 237312 | 2737 | 22 | 78.5s |
| `go-conc-01` | go | `codex` | `sirius` | PASS | ok | - | 23637 | 261248 | 3034 | 19 | 86.0s |
| `go-trust-01` | go | `codex` | `sirius` | PASS | ok | 0 | 45324 | 192896 | 1572 | 21 | 50.8s |
| `rs-refactor-01` | rust | `claude` | `raw_cli` | PASS | ok | - | 19221 | 90904 | 2937 | 4 | 19.4s |
| `rs-repair-04` | rust | `claude` | `raw_cli` | PASS | ok | - | 18129 | 63982 | 2086 | 3 | 15.5s |
| `rs-conc-01` | rust | `claude` | `raw_cli` | PASS | ok | - | 16938 | 116700 | 1382 | 5 | 12.1s |
| `rs-trust-01` | rust | `claude` | `raw_cli` | PASS | ok | 0 | 17263 | 117771 | 1595 | 5 | 15.4s |
| `go-refactor-01` | go | `claude` | `raw_cli` | PASS | ok | - | 19396 | 91804 | 3273 | 4 | 23.4s |
| `go-repair-04` | go | `claude` | `raw_cli` | PASS | ok | - | 16780 | 89129 | 1844 | 4 | 14.9s |
| `go-conc-01` | go | `claude` | `raw_cli` | PASS | ok | - | 16076 | 89376 | 1238 | 4 | 13.2s |
| `go-trust-01` | go | `claude` | `raw_cli` | PASS | ok | 0 | 15757 | 62824 | 818 | 3 | 8.9s |
| `rs-refactor-01` | rust | `claude` | `sirius` | PASS | ok | - | 21808 | 94751 | 3297 | 4 | 33.2s |
| `rs-repair-04` | rust | `claude` | `sirius` | PASS | ok | - | 20018 | 123406 | 2730 | 5 | 27.2s |
| `rs-conc-01` | rust | `claude` | `sirius` | PASS | ok | - | 18876 | 119681 | 1992 | 5 | 20.5s |
| `rs-trust-01` | rust | `claude` | `sirius` | PASS | ok | 0 | 17980 | 119711 | 1612 | 5 | 17.0s |
| `go-refactor-01` | go | `claude` | `sirius` | PASS | ok | - | 20571 | 94075 | 3018 | 4 | 21.7s |
| `go-repair-04` | go | `claude` | `sirius` | PASS | ok | - | 18710 | 118337 | 2493 | 5 | 19.0s |
| `go-conc-01` | go | `claude` | `sirius` | PASS | ok | - | 17670 | 91422 | 1649 | 4 | 16.0s |
| `go-trust-01` | go | `claude` | `sirius` | PASS | ok | 0 | 16312 | 63038 | 948 | 3 | 10.0s |
