# vouch-contracts

Soroban escrow for **Vouch**. Part of the stack: `vouch-api` · `vouch-web` · [`vouch-contracts`](.).

One small contract, deliberately lean:

| Function | Who | |
|---|---|---|
| `create(client, freelancer, token, amounts, review_secs) → id` | client | Validates, **locks the full amount in one transaction** (one signature). |
| `submit(id, i)` | freelancer | Mark a milestone delivered. |
| `approve(id, i)` | client | Pay a milestone (fee to treasury, rest to freelancer). |
| `claim(id, i)` | freelancer | Collect a submitted milestone after the client stayed silent for the review window (1h–30d). |
| `dispute(id, caller)` | either party | Freeze the escrow. |
| `resolve(id, freelancer_bps)` | admin (arbiter) | Split what's still held. |
| `resolve_timeout(id)` | **anyone** | 50/50 after 30 days: funds can never get stuck. |
| `cancel(id)` | client | Full refund, only before any work. |
| `rate(id, rater, score)` | party | 1–5, once each, after the escrow finished; builds `reputation(addr)`. |

Rules are identical to `vouch-api`'s `machine.js`, which is tested with a conservation invariant: payouts never exceed deposits, and a finished escrow pays out exactly what was deposited.

## Build & test

```bash
cargo test
stellar contract build
```

> **Status: written but NOT compiled or run.** The environment this was written in could not download Rust crates, so
> the contract and its 12 tests have never executed. Expect small first-run fixes (SDK version details; pinned to
> `soroban-sdk 23`). The same rules are verified in JavaScript in `vouch-api`. **Get it audited before it holds real value.**

Apache-2.0
