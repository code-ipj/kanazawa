use crate::rpc::Rpc;
use anyhow::Result;
use futures_util::{stream, StreamExt};
use kanazawa_core::events::PumpEvent;
use kanazawa_core::tx::{parse_tx, ParsedTx, RawTx};
use kanazawa_core::Pubkey;
use kanazawa_store::Store;
use rustc_hash::FxHashSet;

#[derive(Clone, Debug)]
pub struct Opts {
    /// Max txs pulled from a creator wallet's history.
    pub creator_txs: usize,
    /// Max txs pulled per mint (trades).
    pub mint_txs: usize,
    /// Oldest txs inspected per wallet when tracing its funder.
    pub funding_txs: usize,
    /// Also trace funders of up to this many top buyers/sellers per scan (0 = off).
    pub deep_wallets: usize,
}
impl Default for Opts {
    fn default() -> Self {
        Self {
            creator_txs: 1000,
            mint_txs: 5000,
            funding_txs: 25,
            deep_wallets: 0,
        }
    }
}

pub struct Scanner<'a> {
    pub rpc: &'a Rpc,
    pub store: &'a Store,
    pub opts: Opts,
    pub log: &'a (dyn Fn(String) + Sync),
}

/// Parse (CPU-bound, done off the async reactor on a blocking pool when large).
pub fn parse_all(raw: Vec<RawTx>) -> Vec<ParsedTx> {
    raw.iter().filter_map(parse_tx).collect()
}

impl<'a> Scanner<'a> {
    async fn ingest(&self, raw: Vec<RawTx>) -> Result<Vec<ParsedTx>> {
        let parsed = tokio::task::spawn_blocking(move || parse_all(raw)).await?;
        self.store.save(&parsed).await?;
        Ok(parsed)
    }

    /// Scan one creator wallet: its history (create + dev buys + spray + funding),
    /// then every coin's trade history.
    pub async fn scan_creator(&self, creator: &Pubkey) -> Result<Vec<Pubkey>> {
        (self.log)(format!(
            "creator {}: fetching wallet history",
            creator.short()
        ));
        let raw = self
            .rpc
            .history(&creator.to_b58(), self.opts.creator_txs, false)
            .await?;
        let parsed = self.ingest(raw).await?;
        let mints: Vec<Pubkey> = parsed
            .iter()
            .flat_map(|p| p.events.iter())
            .filter_map(|e| match e {
                PumpEvent::Create(c) if c.creator == *creator => Some(c.mint),
                _ => None,
            })
            .collect::<FxHashSet<_>>()
            .into_iter()
            .collect();
        (self.log)(format!(
            "creator {}: {} launches found",
            creator.short(),
            mints.len()
        ));
        for m in &mints {
            self.scan_mint_trades(m).await?;
        }
        self.trace_funding(&[*creator]).await?;
        Ok(mints)
    }

    /// Pull a mint's trades. Returns the pump creator if its create event was seen.
    pub async fn scan_mint_trades(&self, mint: &Pubkey) -> Result<Option<Pubkey>> {
        let raw = self
            .rpc
            .history(&mint.to_b58(), self.opts.mint_txs, false)
            .await?;
        let n = raw.len();
        let parsed = self.ingest(raw).await?;
        let creator = parsed
            .iter()
            .flat_map(|p| p.events.iter())
            .find_map(|e| match e {
                PumpEvent::Create(c) if c.mint == *mint => Some(c.creator),
                _ => None,
            });
        (self.log)(format!("mint {}: {} txs", mint.short(), n));
        Ok(creator)
    }

    /// Scan from a mint: find its creator, then do the full creator scan.
    pub async fn scan_mint(&self, mint: &Pubkey) -> Result<Option<Pubkey>> {
        let creator = self.scan_mint_trades(mint).await?;
        if let Some(c) = creator {
            self.scan_creator(&c).await?;
        }
        Ok(creator)
    }

    /// For each wallet fetch its oldest txs and store them (funding records are
    /// derived from them). Skips wallets already traced.
    pub async fn trace_funding(&self, wallets: &[Pubkey]) -> Result<()> {
        let mut todo = Vec::new();
        for w in wallets {
            if !self.store.is_scanned(w).await? {
                todo.push(*w);
            }
        }
        let n = self.opts.funding_txs;
        let res: Vec<(Pubkey, Result<Vec<RawTx>>)> = stream::iter(todo)
            .map(|w| async move { (w, self.rpc.history(&w.to_b58(), n, true).await) })
            .buffer_unordered(self.rpc.concurrency)
            .collect()
            .await;
        for (w, r) in res {
            match r {
                Ok(raw) => {
                    self.ingest(raw).await?;
                    self.store.mark_scanned(&w).await?;
                }
                Err(e) => (self.log)(format!("funding trace {} failed: {e}", w.short())),
            }
        }
        Ok(())
    }

    /// Trace funders for the most active wallets on stored coins (cheap-first:
    /// largest total SOL volume), excluding already traced ones.
    pub async fn deep_funding(&self) -> Result<()> {
        if self.opts.deep_wallets == 0 {
            return Ok(());
        }
        let ds = self.store.load_dataset().await?;
        let mut vol: rustc_hash::FxHashMap<Pubkey, u64> = Default::default();
        for t in &ds.trades {
            *vol.entry(t.user).or_default() += t.sol_lamports;
        }
        let mut v: Vec<_> = vol.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        let wallets: Vec<Pubkey> = v
            .into_iter()
            .take(self.opts.deep_wallets)
            .map(|x| x.0)
            .collect();
        (self.log)(format!("tracing funders of {} top wallets", wallets.len()));
        self.trace_funding(&wallets).await
    }
}

/// Fill `balance_lamports` for every funder in the report (concurrent `getBalance`).
pub async fn enrich_balances(rpc: &Rpc, report: &mut kanazawa_core::detect::Report) {
    let keys: Vec<Pubkey> = report
        .factories
        .iter()
        .flat_map(|f| f.funders.iter().map(|x| x.funder))
        .collect();
    let res: Vec<(Pubkey, Option<u64>)> = stream::iter(keys)
        .map(|k| async move { (k, rpc.balance(&k.to_b58()).await.ok()) })
        .buffer_unordered(rpc.concurrency)
        .collect()
        .await;
    let m: rustc_hash::FxHashMap<_, _> = res.into_iter().collect();
    for f in &mut report.factories {
        for x in &mut f.funders {
            x.balance_lamports = m.get(&x.funder).copied().flatten();
        }
    }
}
