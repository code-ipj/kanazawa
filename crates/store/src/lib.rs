//! Persistence on Turso (pure-Rust SQLite-compatible engine, `turso` crate).
use anyhow::{anyhow, Result};
use kanazawa_core::model::{Coin, Dataset, Distribution, Funding, Trade};
use kanazawa_core::tx::ParsedTx;
use kanazawa_core::Pubkey;
use turso::{Builder, Connection, Database, Value};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS seen_tx (sig TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS coins (
  mint TEXT PRIMARY KEY, creator TEXT NOT NULL, name TEXT, symbol TEXT,
  created_ts INTEGER NOT NULL, create_sig TEXT);
CREATE INDEX IF NOT EXISTS coins_creator ON coins(creator);
CREATE TABLE IF NOT EXISTS completes (mint TEXT PRIMARY KEY, ts INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS trades (
  sig TEXT NOT NULL, slot INTEGER, mint TEXT NOT NULL, usr TEXT NOT NULL, is_buy INTEGER NOT NULL,
  sol INTEGER NOT NULL, tokens INTEGER NOT NULL, ts INTEGER NOT NULL,
  creator_fee INTEGER NOT NULL, fee INTEGER NOT NULL, real_token_reserves INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS trades_mint ON trades(mint);
CREATE INDEX IF NOT EXISTS trades_usr ON trades(usr);
CREATE TABLE IF NOT EXISTS distributions (
  sig TEXT NOT NULL, ts INTEGER NOT NULL, mint TEXT NOT NULL, sender TEXT NOT NULL, recipients TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS dist_mint ON distributions(mint);
CREATE TABLE IF NOT EXISTS fundings (
  sig TEXT NOT NULL, ts INTEGER NOT NULL, wallet TEXT NOT NULL, funder TEXT NOT NULL, lamports INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS fund_wallet ON fundings(wallet);
CREATE INDEX IF NOT EXISTS fund_funder ON fundings(funder);
CREATE TABLE IF NOT EXISTS wallet_scanned (wallet TEXT PRIMARY KEY);
";

pub struct Store {
    _db: Database,
    conn: Connection,
}

fn t(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}
fn i(n: impl TryInto<i64>) -> Value {
    Value::Integer(n.try_into().unwrap_or(i64::MAX))
}
fn pk(s: &str) -> Result<Pubkey> {
    s.parse().map_err(|e| anyhow!("{e}"))
}

impl Store {
    pub async fn open(path: &str) -> Result<Self> {
        let db = Builder::new_local(path).build().await?;
        let conn = db.connect()?;
        conn.execute_batch(SCHEMA).await?;
        Ok(Self { _db: db, conn })
    }

    /// Signatures from `sigs` that were not ingested yet.
    pub async fn unseen(&self, sigs: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut stmt = self
            .conn
            .prepare("SELECT 1 FROM seen_tx WHERE sig = ?1")
            .await?;
        for s in sigs {
            let mut rows = stmt.query([t(s.as_str())]).await?;
            if rows.next().await?.is_none() {
                out.push(s.clone());
            }
            drop(rows);
            stmt.reset()?;
        }
        Ok(out)
    }

    pub async fn mark_scanned(&self, wallet: &Pubkey) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO wallet_scanned VALUES (?1)",
                [t(wallet.to_b58())],
            )
            .await?;
        Ok(())
    }
    pub async fn is_scanned(&self, wallet: &Pubkey) -> Result<bool> {
        let mut rows = self
            .conn
            .query(
                "SELECT 1 FROM wallet_scanned WHERE wallet = ?1",
                [t(wallet.to_b58())],
            )
            .await?;
        Ok(rows.next().await?.is_some())
    }

    /// Persist parsed transactions atomically (idempotent per signature).
    pub async fn save(&self, txs: &[ParsedTx]) -> Result<()> {
        if txs.is_empty() {
            return Ok(());
        }
        self.conn.execute("BEGIN", ()).await?;
        match self.save_inner(txs).await {
            Ok(()) => {
                self.conn.execute("COMMIT", ()).await?;
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute("ROLLBACK", ()).await;
                Err(e)
            }
        }
    }

    async fn save_inner(&self, txs: &[ParsedTx]) -> Result<()> {
        let c = &self.conn;
        let mut seen = c
            .prepare("INSERT OR IGNORE INTO seen_tx VALUES (?1)")
            .await?;
        let mut chk = c.prepare("SELECT 1 FROM seen_tx WHERE sig = ?1").await?;
        let mut coin = c
            .prepare("INSERT OR REPLACE INTO coins VALUES (?1,?2,?3,?4,?5,?6)")
            .await?;
        let mut comp = c
            .prepare("INSERT OR REPLACE INTO completes VALUES (?1,?2)")
            .await?;
        let mut trade = c
            .prepare("INSERT INTO trades VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)")
            .await?;
        let mut dist = c
            .prepare("INSERT INTO distributions VALUES (?1,?2,?3,?4,?5)")
            .await?;
        let mut fund = c
            .prepare("INSERT INTO fundings VALUES (?1,?2,?3,?4,?5)")
            .await?;
        for p in txs {
            let mut rows = chk.query([t(p.sig.as_str())]).await?;
            let dup = rows.next().await?.is_some();
            drop(rows);
            chk.reset()?;
            if dup {
                continue;
            }
            seen.execute([t(p.sig.as_str())]).await?;
            seen.reset()?;
            let r = p.records();
            for x in &r.coins {
                coin.execute(vec![
                    t(x.mint.to_b58()),
                    t(x.creator.to_b58()),
                    t(x.name.as_str()),
                    t(x.symbol.as_str()),
                    i(x.created_ts),
                    t(x.create_sig.as_str()),
                ])
                .await?;
                coin.reset()?;
            }
            for (m, ts) in &r.completes {
                comp.execute(vec![t(m.to_b58()), i(*ts)]).await?;
                comp.reset()?;
            }
            for x in &r.trades {
                trade
                    .execute(vec![
                        t(x.sig.as_str()),
                        i(x.slot),
                        t(x.mint.to_b58()),
                        t(x.user.to_b58()),
                        i(x.is_buy as i64),
                        i(x.sol_lamports),
                        i(x.token_amount),
                        i(x.ts),
                        i(x.creator_fee),
                        i(x.fee),
                        i(x.real_token_reserves),
                    ])
                    .await?;
                trade.reset()?;
            }
            for x in &r.distributions {
                let rec: Vec<(String, u64)> =
                    x.recipients.iter().map(|(k, a)| (k.to_b58(), *a)).collect();
                dist.execute(vec![
                    t(x.sig.as_str()),
                    i(x.ts),
                    t(x.mint.to_b58()),
                    t(x.from.to_b58()),
                    t(serde_json::to_string(&rec)?),
                ])
                .await?;
                dist.reset()?;
            }
            for x in &r.fundings {
                fund.execute(vec![
                    t(x.sig.as_str()),
                    i(x.ts),
                    t(x.wallet.to_b58()),
                    t(x.funder.to_b58()),
                    i(x.lamports),
                ])
                .await?;
                fund.reset()?;
            }
        }
        Ok(())
    }

    pub async fn load_dataset(&self) -> Result<Dataset> {
        let mut ds = Dataset::default();
        let mut grads = std::collections::HashMap::new();
        let mut rows = self
            .conn
            .query("SELECT mint, ts FROM completes", ())
            .await?;
        while let Some(r) = rows.next().await? {
            grads.insert(r.get::<String>(0)?, r.get::<i64>(1)?);
        }
        let mut rows = self
            .conn
            .query(
                "SELECT mint, creator, name, symbol, created_ts, create_sig FROM coins",
                (),
            )
            .await?;
        while let Some(r) = rows.next().await? {
            let mint: String = r.get(0)?;
            ds.coins.push(Coin {
                graduated_ts: grads.get(&mint).copied(),
                mint: pk(&mint)?,
                creator: pk(&r.get::<String>(1)?)?,
                name: r.get::<String>(2).unwrap_or_default(),
                symbol: r.get::<String>(3).unwrap_or_default(),
                created_ts: r.get(4)?,
                create_sig: r.get::<String>(5).unwrap_or_default(),
            });
        }
        let mut rows = self
            .conn
            .query("SELECT sig, slot, mint, usr, is_buy, sol, tokens, ts, creator_fee, fee, real_token_reserves FROM trades", ())
            .await?;
        while let Some(r) = rows.next().await? {
            ds.trades.push(Trade {
                sig: r.get(0)?,
                slot: r.get::<i64>(1)? as u64,
                mint: pk(&r.get::<String>(2)?)?,
                user: pk(&r.get::<String>(3)?)?,
                is_buy: r.get::<i64>(4)? != 0,
                sol_lamports: r.get::<i64>(5)? as u64,
                token_amount: r.get::<i64>(6)? as u64,
                ts: r.get(7)?,
                creator_fee: r.get::<i64>(8)? as u64,
                fee: r.get::<i64>(9)? as u64,
                real_token_reserves: r.get::<i64>(10)? as u64,
            });
        }
        let mut rows = self
            .conn
            .query(
                "SELECT sig, ts, mint, sender, recipients FROM distributions",
                (),
            )
            .await?;
        while let Some(r) = rows.next().await? {
            let rec: Vec<(String, u64)> = serde_json::from_str(&r.get::<String>(4)?)?;
            ds.distributions.push(Distribution {
                sig: r.get(0)?,
                ts: r.get(1)?,
                mint: pk(&r.get::<String>(2)?)?,
                from: pk(&r.get::<String>(3)?)?,
                recipients: rec
                    .into_iter()
                    .filter_map(|(k, a)| Some((k.parse().ok()?, a)))
                    .collect(),
            });
        }
        let mut rows = self
            .conn
            .query("SELECT sig, ts, wallet, funder, lamports FROM fundings", ())
            .await?;
        while let Some(r) = rows.next().await? {
            ds.fundings.push(Funding {
                sig: r.get(0)?,
                ts: r.get(1)?,
                wallet: pk(&r.get::<String>(2)?)?,
                funder: pk(&r.get::<String>(3)?)?,
                lamports: r.get::<i64>(4)? as u64,
            });
        }
        Ok(ds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kanazawa_core::events::{CompleteEv, CreateEv, PumpEvent, TradeEv};

    fn k(n: u8) -> Pubkey {
        Pubkey([n; 32])
    }

    #[tokio::test]
    async fn roundtrip_and_idempotent() {
        let path = std::env::temp_dir().join(format!("kz-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = Store::open(path.to_str().unwrap()).await.unwrap();
        let mk = |sig: &str, events: Vec<PumpEvent>| ParsedTx {
            sig: sig.into(),
            slot: 1,
            ts: 10,
            signer: k(1),
            events,
            ..Default::default()
        };
        let txs = vec![
            mk(
                "a",
                vec![PumpEvent::Create(CreateEv {
                    name: "N".into(),
                    symbol: "S".into(),
                    uri: "".into(),
                    mint: k(2),
                    bonding_curve: k(3),
                    user: k(1),
                    creator: k(1),
                    timestamp: 10,
                })],
            ),
            mk(
                "b",
                vec![PumpEvent::Trade(TradeEv {
                    mint: k(2),
                    sol_amount: 5,
                    token_amount: 6,
                    is_buy: true,
                    user: k(1),
                    timestamp: 11,
                    virtual_sol_reserves: 0,
                    virtual_token_reserves: 0,
                    real_sol_reserves: 0,
                    real_token_reserves: 0,
                    fee: 1,
                    creator: k(1),
                    creator_fee: 2,
                })],
            ),
            mk(
                "c",
                vec![PumpEvent::Complete(CompleteEv {
                    user: k(1),
                    mint: k(2),
                    bonding_curve: k(3),
                    timestamp: 99,
                })],
            ),
        ];
        store.save(&txs).await.unwrap();
        store.save(&txs).await.unwrap(); // idempotent
        let ds = store.load_dataset().await.unwrap();
        assert_eq!((ds.coins.len(), ds.trades.len()), (1, 1));
        assert_eq!(ds.coins[0].graduated_ts, Some(99));
        assert_eq!(ds.trades[0].creator_fee, 2);
        assert_eq!(
            store.unseen(&["a".into(), "z".into()]).await.unwrap(),
            vec!["z".to_string()]
        );
        let _ = std::fs::remove_file(&path);
    }
}
