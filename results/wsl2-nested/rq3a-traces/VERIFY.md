# RQ3a pass-1 trace verification (ADR-019 amendment 1)

Two consecutive exports (`scripts/agent.sh replay export <trace>`, 2026-12-27, orchestrator `--prewarm tierA`), compared byte for byte.
D2.json is the dropped trace's earlier export (not reproduced: cut edit reply, see ADR-019 amendment 1).

| trace | reproduced | accepted differences | script sha256 (export 1) | export 2 | wall export 1 / 2 (s) |
|---|---|---|---|---|---|
| D1 | yes | 0 | `1a8a224cdaf1d213` | identical | 5.5 / 5.0 |
| D3 | yes | 1 | `6a44b9a08bfb4c60` | identical | 10.0 / 11.4 |
| D4 | yes | 0 | `dcce9cde14469762` | identical | 5.1 / 4.3 |
| L1 | yes | 0 | `90f48be58214d510` | identical | 85.6 / 85.8 |
| L2 | yes | 0 | `fb5b971765dfcf20` | identical | 10.4 / 5.7 |

D3's accepted difference: attempt 4 replays as `rejected` (never applied, no test run) instead of `reverted` (applied, 127 passed / 4 failed, reverted).
