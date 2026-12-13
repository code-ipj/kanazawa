use crate::Pubkey;
use serde::{Deserialize, Serialize};

pub const LAMPORTS_PER_SOL: f64 = 1_000_000_000.0;
pub fn sol(lamports: i128) -> f64 {
    lamports as f64 / LAMPORTS_PER_SOL
}

/// A token launch (from `CreateEvent`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Coin {
    pub mint: Pubkey,
    pub creator: Pubkey,
    pub name: String,
    pub symbol: String,
    pub created_ts: i64,
    pub create_sig: String,
    /// Set when a `CompleteEvent` (bonding curve complete) was seen.
    pub graduated_ts: Option<i64>,
}

/// One bonding-curve buy or sell (from `TradeEvent`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Trade {
    pub sig: String,
    pub slot: u64,
    pub mint: Pubkey,
    pub user: Pubkey,
    pub is_buy: bool,
    pub sol_lamports: u64,
    pub token_amount: u64,
    pub ts: i64,
    pub creator_fee: u64,
    pub fee: u64,
    pub real_token_reserves: u64,
}

/// Supply moved wallet-to-wallet outside the bonding curve, e.g. a dev
/// spraying tokens to many wallets in one transaction.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Distribution {
    pub sig: String,
    pub ts: i64,
    pub mint: Pubkey,
    pub from: Pubkey,
    pub recipients: Vec<(Pubkey, u64)>,
}

/// A plain SOL top-up: `funder` -> `wallet`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Funding {
    pub sig: String,
    pub ts: i64,
    pub wallet: Pubkey,
    pub funder: Pubkey,
    pub lamports: u64,
}

/// Everything known about a set of launches; the input of the detectors.
#[derive(Default, Clone, Debug)]
pub struct Dataset {
    pub coins: Vec<Coin>,
    pub trades: Vec<Trade>,
    pub distributions: Vec<Distribution>,
    pub fundings: Vec<Funding>,
}
