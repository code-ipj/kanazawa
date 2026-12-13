# kanazawa

Detection, tracking and monitoring of **pump.fun "memecoin factories"**: dev clusters whose coins graduate at an abnormal rate because the launch is scripted, not organic. Written in Rust (core, CLI, Tauri GUI), storage on [Turso](https://github.com/tursodatabase/turso) (pure-Rust SQLite-compatible engine).

Nothing here is tied to specific wallets. It detects the pattern generically:

| Signal | How it is detected |
|---|---|
| High-graduation dev clusters | creators grouped by shared pusher wallets, shared spray recipients, shared funders (union-find); graduation rate vs the platform baseline (default 1%) |
| Dev large buy at launch | creator buys >= N SOL within 60s of `CreateEvent` |
| Fast graduation via one pusher | `CompleteEvent`/curve drained within N s; the completing buy's wallet is the "pusher", tracked across coins |
| Dev supply spray | creator sends >= 5 wallets >= 30% of supply (token balance deltas of non-swap txs) |
| Shared funders | earliest SOL top-up per wallet; funders that fed many of the factory's trading wallets |
| Factory P&L, victims | per-wallet net SOL (fees included) split into core insiders / funded insiders / victims; creator fees summed |

Output per factory: coins, graduated, lift vs baseline, script matches, avg time-to-graduate, profit, victim count and how many lost money, funder fan-out (+ optional live SOL balance).

## Layout

- `crates/core`: IO-free. Event decoding (layouts verified against the official pump IDL), tx parsing, `detect::analyze`.
- `crates/store`: Turso persistence (idempotent per tx signature).
- `crates/ingest`: JSON-RPC client (batched `getTransaction`; Helius `getTransactionsForAddress` fast path incl. oldest-first for funder tracing), `logsSubscribe` live watcher, scan pipelines.
- `crates/cli`: `kanazawa` binary.
- `src-tauri` + `ui/`: Tauri 2 desktop app (static HTML/JS, no node toolchain needed).

## Use

```sh
export KANAZAWA_RPC='https://mainnet.helius-rpc.com/?api-key=…'   # any RPC works; Helius is much faster
export KANAZAWA_WS='wss://mainnet.helius-rpc.com/?api-key=…'
cargo run -p kanazawa-cli -- scan --creator <dev-wallet> [--mint <mint>]
cargo run -p kanazawa-cli -- analyze [--balances] [--ignore <exchange-wallet>]
cargo run -p kanazawa-cli -- watch          # live alerts
cargo run -p kanazawa-cli -- demo           # synthetic fixture, no network
cargo run -p kanazawa-app                   # GUI (Linux needs libwebkit2gtk-4.1-dev, libgtk-3-dev)
```

Scanning a few seed devs then `analyze` surfaces linked wallets; feed newly found pushers/devs back into `scan` to grow the cluster.

## Notes and limits

- pump.fun emits events via Anchor `emit_cpi!`, so they are decoded from inner instructions (legacy `Program data:` logs also handled). `TradeEvent` is decoded by its stable prefix, so new trailing fields don't break it.
- Realized P&L only: tokens still held are valued at zero. Funder/insider attribution is heuristic: use `--ignore` for exchanges/routers so they are not linked into clusters.
- Pump AMM (post-graduation) trades are not ingested yet; the factory's post-graduation exit is inferred from curve-phase data and token sprays.
- Speed: analysis of 20k coins / 2M trades takes about 1s single-threaded in release (`cargo test -p kanazawa-core --release -- --ignored --nocapture`). Network is the real bottleneck, hence batching, concurrency and the Helius path.
- Live RPC paths were written against the documented APIs but could not be exercised in the build sandbox (outbound RPC blocked); unit tests cover decoding, parsing, storage and detection.
