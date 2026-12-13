//! Synthetic fixture: two devs sharing one pusher run the full "script".
//! Used by tests, the GUI demo mode and docs. Wallets here are NOT real.
use crate::detect::TOKEN_SUPPLY_RAW;
use crate::model::{Coin, Dataset, Distribution, Funding, Trade};
use crate::Pubkey;

pub fn k(n: u8) -> Pubkey {
    Pubkey([n; 32])
}

fn tr(mint: u8, user: Pubkey, buy: bool, sol: u64, ts: i64, real: u64, sig: &str) -> Trade {
    Trade {
        sig: sig.into(),
        slot: ts as u64,
        mint: k(mint),
        user,
        is_buy: buy,
        sol_lamports: sol,
        token_amount: 1,
        ts,
        creator_fee: sol / 100,
        fee: sol / 100,
        real_token_reserves: real,
    }
}

/// Two devs sharing one pusher; every coin graduates in <3 min, dev buys 69 SOL,
/// dev sprays 8 wallets; 30 victims buy then lose.
pub fn scenario() -> Dataset {
    let (dev_a, dev_b, pusher, funder) = (k(200), k(201), k(210), k(220));
    let mut ds = Dataset::default();
    for (n, dev) in [(1u8, dev_a), (2, dev_a), (3, dev_b), (4, dev_b)] {
        ds.coins.push(Coin {
            mint: k(n),
            creator: dev,
            name: format!("Demo {n}"),
            symbol: format!("DEMO{n}"),
            created_ts: 1000,
            create_sig: format!("c{n}"),
            graduated_ts: Some(1100),
        });
        ds.trades
            .push(tr(n, dev, true, 69_000_000_000, 1000, 800, "d"));
        ds.trades
            .push(tr(n, pusher, true, 15_000_000_000, 1090, 0, "p"));
        for v in 0..30u8 {
            let victim = k(100 + v);
            ds.trades
                .push(tr(n, victim, true, 1_000_000_000, 1050, 500, "v"));
            ds.trades
                .push(tr(n, victim, false, 300_000_000, 1500, 0, "vs"));
        }
        let recips: Vec<(Pubkey, u64)> = (0..8u8)
            .map(|i| (k(150 + i + n * 10), TOKEN_SUPPLY_RAW / 10))
            .collect();
        for (w, _) in &recips {
            ds.trades
                .push(tr(n, *w, false, 15_000_000_000, 1130, 0, "x"));
        }
        ds.distributions.push(Distribution {
            sig: "s".into(),
            ts: 1120,
            mint: k(n),
            from: dev,
            recipients: recips,
        });
    }
    ds.fundings.push(Funding {
        sig: "f".into(),
        ts: 1,
        wallet: dev_a,
        funder,
        lamports: 1,
    });
    ds
}
