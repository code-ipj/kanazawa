//! Live monitor: `logsSubscribe` on the pump.fun program (confirmed), fetch the
//! full tx (events are emitted via CPI, not in logs), store and raise alerts.
use crate::rpc::Rpc;
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use kanazawa_core::events::{PumpEvent, PUMP_PROGRAM};
use kanazawa_core::tx::parse_tx;
use kanazawa_core::Pubkey;
use kanazawa_store::Store;
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone, Debug, Serialize)]
pub struct Alert {
    pub ts: i64,
    pub kind: String,
    pub creator: Pubkey,
    pub mint: Option<Pubkey>,
    pub message: String,
}

#[derive(Default, Clone, Copy)]
struct Stat {
    coins: u32,
    grads: u32,
}

pub struct WatchCfg {
    pub min_coins: u32,
    pub min_rate: f64,
    pub dev_buy_sol: f64,
}
impl Default for WatchCfg {
    fn default() -> Self {
        Self {
            min_coins: 3,
            min_rate: 0.3,
            dev_buy_sol: 20.0,
        }
    }
}

/// Runs forever (reconnects with backoff). Alerts are sent on `tx`.
pub async fn run(
    rpc: &Rpc,
    ws_url: &str,
    store: &Store,
    cfg: WatchCfg,
    tx: mpsc::UnboundedSender<Alert>,
) -> Result<()> {
    let mut stats: FxHashMap<Pubkey, Stat> = FxHashMap::default();
    let mut creator_of: FxHashMap<Pubkey, Pubkey> = FxHashMap::default();
    // Seed from the DB so history informs live alerts.
    let ds = store.load_dataset().await?;
    for c in &ds.coins {
        creator_of.insert(c.mint, c.creator);
        let s = stats.entry(c.creator).or_default();
        s.coins += 1;
        s.grads += c.graduated_ts.is_some() as u32;
    }
    let mut backoff = 1u64;
    loop {
        let r = session(rpc, ws_url, store, &cfg, &tx, &mut stats, &mut creator_of).await;
        if tx.is_closed() {
            return Ok(());
        }
        if let Err(e) = r {
            let _ = tx.send(Alert {
                ts: 0,
                kind: "ws_error".into(),
                creator: Pubkey::ZERO,
                mint: None,
                message: e.to_string(),
            });
        }
        tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

async fn session(
    rpc: &Rpc,
    ws_url: &str,
    store: &Store,
    cfg: &WatchCfg,
    tx: &mpsc::UnboundedSender<Alert>,
    stats: &mut FxHashMap<Pubkey, Stat>,
    creator_of: &mut FxHashMap<Pubkey, Pubkey>,
) -> Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url).await?;
    ws.send(Message::text(
        json!({"jsonrpc":"2.0","id":1,"method":"logsSubscribe",
               "params":[{"mentions":[PUMP_PROGRAM]},{"commitment":"confirmed"}]})
        .to_string(),
    ))
    .await?;
    let (sig_tx, mut sig_rx) = mpsc::channel::<String>(4096);
    // Reader task: ws -> signatures.
    let reader = tokio::spawn(async move {
        while let Some(m) = ws.next().await {
            let Ok(Message::Text(t)) = m else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&t) else {
                continue;
            };
            let val = &v["params"]["result"]["value"];
            if val["err"].is_null() {
                if let Some(s) = val["signature"].as_str() {
                    if sig_tx.send(s.to_string()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut batch: Vec<String> = Vec::with_capacity(32);
    loop {
        // Gather up to `rpc.batch` signatures without waiting on a quiet feed.
        let n = sig_rx.recv_many(&mut batch, rpc.batch.max(1)).await;
        if n == 0 {
            reader.abort();
            anyhow::bail!("websocket closed");
        }
        let sigs = std::mem::take(&mut batch);
        let raw = rpc.transactions(&sigs).await;
        let parsed: Vec<_> = raw.iter().filter_map(parse_tx).collect();
        store.save(&parsed).await?;
        for p in &parsed {
            for e in &p.events {
                match e {
                    PumpEvent::Create(c) => {
                        creator_of.insert(c.mint, c.creator);
                        let s = stats.entry(c.creator).or_default();
                        s.coins += 1;
                        let s = *s;
                        if s.coins >= cfg.min_coins
                            && s.grads as f64 / s.coins as f64 >= cfg.min_rate
                        {
                            let _ = tx.send(Alert {
                                ts: c.timestamp,
                                kind: "known_factory_launch".into(),
                                creator: c.creator,
                                mint: Some(c.mint),
                                message: format!(
                                    "{} ({}) launched by creator with {}/{} graduated ({:.0}%)",
                                    c.symbol,
                                    c.mint.short(),
                                    s.grads,
                                    s.coins,
                                    100.0 * s.grads as f64 / s.coins as f64
                                ),
                            });
                        }
                    }
                    PumpEvent::Trade(t) => {
                        // Dev buying heavily right at launch.
                        if t.is_buy
                            && t.user == t.creator
                            && t.creator != Pubkey::ZERO
                            && t.sol_amount as f64 / 1e9 >= cfg.dev_buy_sol
                        {
                            let _ = tx.send(Alert {
                                ts: t.timestamp,
                                kind: "dev_large_buy".into(),
                                creator: t.creator,
                                mint: Some(t.mint),
                                message: format!(
                                    "dev bought {:.1} SOL of {}",
                                    t.sol_amount as f64 / 1e9,
                                    t.mint.short()
                                ),
                            });
                        }
                    }
                    PumpEvent::Complete(c) => {
                        if let Some(cr) = creator_of.get(&c.mint) {
                            let s = stats.entry(*cr).or_default();
                            s.grads += 1;
                            let s = *s;
                            if s.coins >= cfg.min_coins
                                && s.grads as f64 / s.coins as f64 >= cfg.min_rate
                            {
                                let _ = tx.send(Alert {
                                    ts: c.timestamp,
                                    kind: "factory_graduation".into(),
                                    creator: *cr,
                                    mint: Some(c.mint),
                                    message: format!(
                                        "{} graduated; creator now {}/{} graduated",
                                        c.mint.short(),
                                        s.grads,
                                        s.coins
                                    ),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
}
