//! Parsing of `getTransaction` / Helius `getTransactionsForAddress` payloads
//! (encoding `json`, v0 supported) into factory-relevant records.
use crate::events::{self, PumpEvent, PUMP_AMM_PROGRAM, PUMP_PROGRAM};
use crate::model::{Coin, Distribution, Funding, Trade};
use crate::Pubkey;
use rustc_hash::FxHashMap;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawTx {
    pub slot: u64,
    pub block_time: Option<i64>,
    pub transaction: RawTransaction,
    pub meta: Option<RawMeta>,
}
#[derive(Debug, Deserialize)]
pub struct RawTransaction {
    pub signatures: Vec<String>,
    pub message: RawMessage,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawMessage {
    pub account_keys: Vec<String>,
    pub instructions: Vec<RawIx>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawIx {
    pub program_id_index: usize,
    #[serde(default)]
    pub data: String,
}
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawMeta {
    pub err: Option<serde_json::Value>,
    #[serde(default)]
    pub pre_balances: Vec<u64>,
    #[serde(default)]
    pub post_balances: Vec<u64>,
    #[serde(default)]
    pub pre_token_balances: Vec<RawTokenBal>,
    #[serde(default)]
    pub post_token_balances: Vec<RawTokenBal>,
    #[serde(default)]
    pub inner_instructions: Vec<RawInner>,
    #[serde(default)]
    pub loaded_addresses: RawLoaded,
    #[serde(default)]
    pub log_messages: Vec<String>,
}
#[derive(Debug, Deserialize, Default)]
pub struct RawLoaded {
    #[serde(default)]
    pub writable: Vec<String>,
    #[serde(default)]
    pub readonly: Vec<String>,
}
#[derive(Debug, Deserialize)]
pub struct RawInner {
    pub instructions: Vec<RawIx>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawTokenBal {
    pub account_index: usize,
    pub mint: String,
    #[serde(default)]
    pub owner: Option<String>,
    pub ui_token_amount: RawAmount,
}
#[derive(Debug, Deserialize)]
pub struct RawAmount {
    pub amount: String,
}

#[derive(Debug, Default)]
pub struct ParsedTx {
    pub sig: String,
    pub slot: u64,
    pub ts: i64,
    pub signer: Pubkey,
    pub events: Vec<PumpEvent>,
    /// (account, lamport delta) for every account whose balance changed.
    pub sol_deltas: Vec<(Pubkey, i64)>,
    /// (owner, mint, raw token delta)
    pub token_deltas: Vec<(Pubkey, Pubkey, i128)>,
    pub touches_amm: bool,
}

pub fn parse_tx(raw: &RawTx) -> Option<ParsedTx> {
    let meta = raw.meta.as_ref()?;
    if meta.err.is_some() {
        return None;
    }
    let sig = raw.transaction.signatures.first()?.clone();
    let mut keys: Vec<Pubkey> = Vec::with_capacity(raw.transaction.message.account_keys.len() + 8);
    for k in raw
        .transaction
        .message
        .account_keys
        .iter()
        .chain(&meta.loaded_addresses.writable)
        .chain(&meta.loaded_addresses.readonly)
    {
        keys.push(k.parse().ok()?);
    }
    let pump: Pubkey = PUMP_PROGRAM.parse().unwrap();
    let amm: Pubkey = PUMP_AMM_PROGRAM.parse().unwrap();

    let mut events = Vec::new();
    for ix in meta.inner_instructions.iter().flat_map(|i| &i.instructions) {
        if keys.get(ix.program_id_index) == Some(&pump) {
            if let Ok(d) = bs58::decode(&ix.data).into_vec() {
                if let Some(e) = events::decode_cpi_event(&d) {
                    events.push(e);
                }
            }
        }
    }
    if events.is_empty() {
        // Legacy `emit!` logs.
        for l in &meta.log_messages {
            if let Some(p) = l.strip_prefix("Program data: ") {
                if let Some(e) = events::decode_log_event(p) {
                    events.push(e);
                }
            }
        }
    }

    let sol_deltas = meta
        .pre_balances
        .iter()
        .zip(&meta.post_balances)
        .enumerate()
        .filter_map(|(i, (a, b))| {
            let d = *b as i64 - *a as i64;
            (d != 0).then(|| keys.get(i).map(|k| (*k, d)))?
        })
        .collect();

    let mut tok: FxHashMap<(Pubkey, Pubkey), i128> = FxHashMap::default();
    for (list, sign) in [
        (&meta.pre_token_balances, -1i128),
        (&meta.post_token_balances, 1),
    ] {
        for b in list {
            let (Some(o), Ok(m), Ok(a)) = (
                b.owner.as_deref().and_then(|o| o.parse::<Pubkey>().ok()),
                b.mint.parse::<Pubkey>(),
                b.ui_token_amount.amount.parse::<i128>(),
            ) else {
                continue;
            };
            *tok.entry((o, m)).or_default() += sign * a;
        }
    }
    let token_deltas = tok
        .into_iter()
        .filter(|(_, d)| *d != 0)
        .map(|((o, m), d)| (o, m, d))
        .collect();

    Some(ParsedTx {
        sig,
        slot: raw.slot,
        ts: raw.block_time.unwrap_or(0),
        signer: *keys.first()?,
        events,
        sol_deltas,
        token_deltas,
        touches_amm: keys.contains(&amm),
    })
}

/// Records extracted from one transaction.
#[derive(Debug, Default)]
pub struct TxRecords {
    pub coins: Vec<Coin>,
    pub trades: Vec<Trade>,
    pub completes: Vec<(Pubkey, i64)>,
    pub distributions: Vec<Distribution>,
    pub fundings: Vec<Funding>,
}

const MIN_FUNDING_LAMPORTS: i64 = 1_000_000; // 0.001 SOL: ignore dust/rent noise

impl ParsedTx {
    pub fn records(&self) -> TxRecords {
        let mut out = TxRecords::default();
        let mut pump_mints: Vec<Pubkey> = Vec::new();
        for e in &self.events {
            match e {
                PumpEvent::Create(c) => {
                    pump_mints.push(c.mint);
                    out.coins.push(Coin {
                        mint: c.mint,
                        creator: c.creator,
                        name: c.name.clone(),
                        symbol: c.symbol.clone(),
                        created_ts: c.timestamp,
                        create_sig: self.sig.clone(),
                        graduated_ts: None,
                    });
                }
                PumpEvent::Trade(t) => {
                    pump_mints.push(t.mint);
                    out.trades.push(Trade {
                        sig: self.sig.clone(),
                        slot: self.slot,
                        mint: t.mint,
                        user: t.user,
                        is_buy: t.is_buy,
                        sol_lamports: t.sol_amount,
                        token_amount: t.token_amount,
                        ts: t.timestamp,
                        creator_fee: t.creator_fee,
                        fee: t.fee,
                        real_token_reserves: t.real_token_reserves,
                    });
                }
                PumpEvent::Complete(c) => {
                    pump_mints.push(c.mint);
                    out.completes.push((c.mint, c.timestamp));
                }
            }
        }

        let sol_of = |k: &Pubkey| {
            self.sol_deltas
                .iter()
                .find(|(a, _)| a == k)
                .map_or(0, |(_, d)| *d)
        };

        // Wallet-to-wallet token spray: one sender loses, others gain, the
        // sender gets no SOL back (so it is not a swap) and no curve trade ran.
        if !self.touches_amm {
            let mut by_mint: FxHashMap<Pubkey, (Option<(Pubkey, i128)>, Vec<(Pubkey, u64)>)> =
                FxHashMap::default();
            for (owner, mint, d) in &self.token_deltas {
                if pump_mints.contains(mint) {
                    continue;
                }
                let e = by_mint.entry(*mint).or_default();
                if *d < 0 {
                    if e.0.map_or(true, |(_, best)| *d < best) {
                        e.0 = Some((*owner, *d));
                    }
                } else {
                    e.1.push((*owner, *d as u64));
                }
            }
            for (mint, (from, mut recips)) in by_mint {
                let Some((from, _)) = from else { continue };
                recips.retain(|(o, _)| *o != from);
                if recips.is_empty() || sol_of(&from) > 0 {
                    continue;
                }
                recips.sort_by(|a, b| b.1.cmp(&a.1));
                out.distributions.push(Distribution {
                    sig: self.sig.clone(),
                    ts: self.ts,
                    mint,
                    from,
                    recipients: recips,
                });
            }
        }

        // SOL top-ups: signer pays, others receive, no token movement/curve trade.
        if self.events.is_empty() && self.token_deltas.is_empty() && !self.touches_amm {
            if sol_of(&self.signer) < 0 {
                for (w, d) in &self.sol_deltas {
                    if *w != self.signer && *d >= MIN_FUNDING_LAMPORTS {
                        out.fundings.push(Funding {
                            sig: self.sig.clone(),
                            ts: self.ts,
                            wallet: *w,
                            funder: self.signer,
                            lamports: *d as u64,
                        });
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{COMPLETE_DISC, EVENT_IX_TAG};

    fn k(n: u8) -> Pubkey {
        Pubkey([n; 32])
    }

    #[test]
    fn parses_cpi_event_spray_and_funding() {
        let mut ev = EVENT_IX_TAG.to_vec();
        ev.extend(COMPLETE_DISC);
        ev.extend(k(1).0);
        ev.extend(k(2).0);
        ev.extend(k(3).0);
        ev.extend(77i64.to_le_bytes());
        let pump: Pubkey = PUMP_PROGRAM.parse().unwrap();
        let j = serde_json::json!({
            "slot": 5, "blockTime": 1000,
            "transaction": {"signatures": ["sig1"], "message": {
                "accountKeys": [k(1).to_b58(), k(9).to_b58()],
                "instructions": []}},
            "meta": {"err": null, "preBalances": [100], "postBalances": [100],
                "loadedAddresses": {"writable": [pump.to_b58()], "readonly": []},
                "innerInstructions": [{"index":0,"instructions":[
                    {"programIdIndex": 2, "accounts": [], "data": bs58::encode(&ev).into_string()}]}]}
        });
        let raw: RawTx = serde_json::from_value(j).unwrap();
        let p = parse_tx(&raw).unwrap();
        assert!(
            matches!(p.events[0], PumpEvent::Complete(ref c) if c.timestamp == 77 && c.mint == k(2))
        );
        assert_eq!(p.records().completes, vec![(k(2), 77)]);

        // spray: k(1) sends mint k(7) to three wallets, no SOL back
        let tb = |idx: usize, owner: Pubkey, amt: &str| {
            serde_json::json!({
            "accountIndex": idx, "mint": k(7).to_b58(), "owner": owner.to_b58(),
            "uiTokenAmount": {"amount": amt}})
        };
        let j = serde_json::json!({
            "slot": 6, "blockTime": 2000,
            "transaction": {"signatures": ["sig2"], "message": {
                "accountKeys": [k(1).to_b58(), k(11).to_b58(), k(12).to_b58(), k(13).to_b58()], "instructions": []}},
            "meta": {"err": null, "preBalances": [10,0,0,0], "postBalances": [5,0,0,0],
                "preTokenBalances": [tb(0, k(1), "900")],
                "postTokenBalances": [tb(0, k(1), "0"), tb(1, k(11), "300"), tb(2, k(12), "300"), tb(3, k(13), "300")]}
        });
        let p = parse_tx(&serde_json::from_value(j).unwrap()).unwrap();
        let r = p.records();
        assert_eq!(r.distributions.len(), 1);
        assert_eq!(r.distributions[0].from, k(1));
        assert_eq!(r.distributions[0].recipients.len(), 3);
        assert!(r.fundings.is_empty());

        // funding: signer pays 2 wallets
        let j = serde_json::json!({
            "slot": 7, "blockTime": 3000,
            "transaction": {"signatures": ["sig3"], "message": {
                "accountKeys": [k(20).to_b58(), k(21).to_b58(), k(22).to_b58()], "instructions": []}},
            "meta": {"err": null, "preBalances": [9_000_000_000u64,0,0], "postBalances": [6_999_995_000u64,1_000_000_000,2_000_000_000]}
        });
        let r = parse_tx(&serde_json::from_value(j).unwrap())
            .unwrap()
            .records();
        assert_eq!(r.fundings.len(), 2);
        assert!(r.fundings.iter().all(|f| f.funder == k(20)));
    }

    #[test]
    fn failed_tx_is_skipped() {
        let j = serde_json::json!({"slot":1,"blockTime":1,
            "transaction":{"signatures":["s"],"message":{"accountKeys":[k(1).to_b58()],"instructions":[]}},
            "meta":{"err":{"InstructionError":[0,"Custom"]}}});
        assert!(parse_tx(&serde_json::from_value(j).unwrap()).is_none());
    }
}
