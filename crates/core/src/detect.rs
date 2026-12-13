//! Factory detection. Input: a [`Dataset`]; output: a [`Report`].
//!
//! Pipeline (all linear/near-linear, hash-indexed by `Pubkey`):
//! 1. per-coin script fingerprint (dev buy, fast graduation, single pusher,
//!    dev token spray);
//! 2. per-creator stats (graduation rate vs the platform baseline);
//! 3. union-find clustering of creators into factories via strong links
//!    (shared pusher / shared spray recipient) and funder links;
//! 4. per-factory P&L (insiders vs victims) and funder fan-out.
use crate::model::{sol, Coin, Dataset, Distribution, Funding, Trade};
use crate::Pubkey;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

/// pump.fun fixed total supply (1B tokens, 6 decimals).
pub const TOKEN_SUPPLY_RAW: u64 = 1_000_000_000_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    /// Platform-wide graduation rate used as the "normal" reference (post: ~1%).
    pub baseline_grad_rate: f64,
    /// Dev buys counted if within this many seconds of launch.
    pub dev_buy_window_secs: i64,
    pub dev_buy_min_sol: f64,
    pub fast_grad_secs: i64,
    /// Spray: creator sends >= this many wallets tokens within `spray_window_secs`.
    pub spray_min_recipients: usize,
    pub spray_min_supply_frac: f64,
    pub spray_window_secs: i64,
    /// Minimum launches for a creator group to be called a factory.
    pub min_factory_coins: usize,
    /// A funder "feeding" a factory must have topped up at least this many of its trading wallets.
    pub funder_min_wallets: usize,
    /// Addresses never used for clustering/insider attribution (exchanges, routers...).
    pub ignore: Vec<Pubkey>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            baseline_grad_rate: 0.01,
            dev_buy_window_secs: 60,
            dev_buy_min_sol: 20.0,
            fast_grad_secs: 180,
            spray_min_recipients: 5,
            spray_min_supply_frac: 0.30,
            spray_window_secs: 6 * 3600,
            min_factory_coins: 3,
            funder_min_wallets: 10,
            ignore: vec![],
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    DevLargeBuy,
    FastGraduation,
    ExternalPusher,
    DevSpray,
    SharedFunder,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoinReport {
    pub mint: Pubkey,
    pub symbol: String,
    pub creator: Pubkey,
    pub created_ts: i64,
    pub graduated: bool,
    pub secs_to_graduate: Option<i64>,
    pub dev_buy_sol: f64,
    pub pusher: Option<Pubkey>,
    pub pusher_sol: f64,
    pub spray_recipients: usize,
    pub spray_supply_frac: f64,
    pub buyers: usize,
    pub trades: usize,
    pub creator_fees_sol: f64,
    pub flags: Vec<Flag>,
    /// graduated && >= 3 script markers
    pub script_match: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreatorReport {
    pub creator: Pubkey,
    pub coins: usize,
    pub graduated: usize,
    pub grad_rate: f64,
    /// grad_rate / baseline
    pub lift: f64,
    pub script_matches: usize,
    pub factory_id: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunderReport {
    pub funder: Pubkey,
    pub wallets_funded: usize,
    pub lamports_sent: u64,
    /// Filled by the ingest layer (`getBalance`), `None` if not looked up.
    pub balance_lamports: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Pnl {
    pub wallets: usize,
    pub spent_sol: f64,
    pub received_sol: f64,
    pub net_sol: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactoryReport {
    pub id: usize,
    pub creators: Vec<Pubkey>,
    pub coins: usize,
    pub graduated: usize,
    pub grad_rate: f64,
    pub lift: f64,
    pub avg_secs_to_graduate: Option<f64>,
    pub script_matches: usize,
    pub shared_pushers: Vec<Pubkey>,
    pub spray_recipients: usize,
    pub funders: Vec<FunderReport>,
    /// creators + pushers + spray recipients
    pub core_insiders: Pnl,
    /// wallets topped up by the factory's funders
    pub funded_insiders: Pnl,
    pub creator_fees_sol: f64,
    /// insiders' trading net + creator fees
    pub factory_profit_sol: f64,
    pub victims: usize,
    pub victims_at_loss: usize,
    pub victims_loss_sol: f64,
    pub score: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Report {
    pub coins: Vec<CoinReport>,
    pub creators: Vec<CreatorReport>,
    pub factories: Vec<FactoryReport>,
}

struct Uf(Vec<usize>);
impl Uf {
    fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[b] = a;
        }
    }
}

/// Net SOL per wallet for one trade: buys cost sol+fees, sells yield sol-fees.
fn signed_cost(t: &Trade) -> i128 {
    let fees = (t.fee + t.creator_fee) as i128;
    if t.is_buy {
        -(t.sol_lamports as i128 + fees)
    } else {
        t.sol_lamports as i128 - fees
    }
}

pub fn analyze(ds: &Dataset, cfg: &Config) -> Report {
    let ignore: FxHashSet<Pubkey> = cfg.ignore.iter().copied().collect();

    // ---- indexes
    let mut trades_by_mint: FxHashMap<Pubkey, Vec<&Trade>> = FxHashMap::default();
    for t in &ds.trades {
        trades_by_mint.entry(t.mint).or_default().push(t);
    }
    for v in trades_by_mint.values_mut() {
        v.sort_unstable_by_key(|t| (t.ts, t.slot));
    }
    let mut dist_by_mint: FxHashMap<Pubkey, Vec<&Distribution>> = FxHashMap::default();
    for d in &ds.distributions {
        dist_by_mint.entry(d.mint).or_default().push(d);
    }
    // earliest meaningful funder per wallet
    let mut first_funding: FxHashMap<Pubkey, &Funding> = FxHashMap::default();
    let mut funded_by: FxHashMap<Pubkey, FxHashMap<Pubkey, u64>> = FxHashMap::default();
    for f in &ds.fundings {
        if ignore.contains(&f.funder) {
            continue;
        }
        first_funding
            .entry(f.wallet)
            .and_modify(|c| {
                if f.ts < c.ts {
                    *c = f
                }
            })
            .or_insert(f);
        *funded_by
            .entry(f.funder)
            .or_default()
            .entry(f.wallet)
            .or_default() += f.lamports;
    }
    let funder_of = |w: &Pubkey| first_funding.get(w).map(|f| f.funder);

    // ---- per coin
    let mut coin_reports: Vec<CoinReport> = Vec::with_capacity(ds.coins.len());
    let mut coin_spray: Vec<FxHashSet<Pubkey>> = Vec::with_capacity(ds.coins.len());
    for c in &ds.coins {
        let empty = Vec::new();
        let trades = trades_by_mint.get(&c.mint).unwrap_or(&empty);
        let (r, spray) = analyze_coin(c, trades, dist_by_mint.get(&c.mint), cfg);
        coin_reports.push(r);
        coin_spray.push(spray);
    }

    // ---- clustering of creators
    let mut creators: Vec<Pubkey> = ds.coins.iter().map(|c| c.creator).collect();
    creators.sort_unstable();
    creators.dedup();
    let cidx: FxHashMap<Pubkey, usize> =
        creators.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    let mut uf = Uf((0..creators.len()).collect());
    // strong links: wallet -> first creator that used it
    let mut owner: FxHashMap<Pubkey, usize> = FxHashMap::default();
    let mut link = |uf: &mut Uf, w: Pubkey, ci: usize| {
        if ignore.contains(&w) {
            return;
        }
        match owner.get(&w) {
            Some(&o) => uf.union(o, ci),
            None => {
                owner.insert(w, ci);
            }
        }
    };
    for (i, c) in ds.coins.iter().enumerate() {
        let ci = cidx[&c.creator];
        let r = &coin_reports[i];
        if let Some(p) = r.pusher {
            if p != c.creator {
                link(&mut uf, p, ci);
            }
        }
        for w in &coin_spray[i] {
            link(&mut uf, *w, ci);
        }
    }
    // weak link: creators sharing a funder
    let mut by_funder: FxHashMap<Pubkey, usize> = FxHashMap::default();
    for (i, c) in creators.iter().enumerate() {
        if let Some(f) = funder_of(c) {
            match by_funder.get(&f) {
                Some(&o) => uf.union(o, i),
                None => {
                    by_funder.insert(f, i);
                }
            }
        }
    }

    // ---- creator reports
    let mut per_creator: FxHashMap<Pubkey, (usize, usize, usize)> = FxHashMap::default();
    for r in &coin_reports {
        let e = per_creator.entry(r.creator).or_default();
        e.0 += 1;
        e.1 += r.graduated as usize;
        e.2 += r.script_match as usize;
    }
    let mut group_of: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for i in 0..creators.len() {
        let root = uf.find(i);
        group_of.entry(root).or_default().push(i);
    }

    let mut factories: Vec<FactoryReport> = Vec::new();
    let mut creator_factory: FxHashMap<Pubkey, usize> = FxHashMap::default();
    let mut groups: Vec<Vec<usize>> = group_of.into_values().collect();
    groups.sort_by_key(|g| g[0]); // deterministic
    for g in groups {
        let gset: FxHashSet<Pubkey> = g.iter().map(|&i| creators[i]).collect();
        let coin_ids: Vec<usize> = (0..ds.coins.len())
            .filter(|&i| gset.contains(&ds.coins[i].creator))
            .collect();
        if coin_ids.len() < cfg.min_factory_coins {
            continue;
        }
        let grad = coin_ids
            .iter()
            .filter(|&&i| coin_reports[i].graduated)
            .count();
        let rate = grad as f64 / coin_ids.len() as f64;
        let lift = rate / cfg.baseline_grad_rate.max(1e-9);
        let matches = coin_ids
            .iter()
            .filter(|&&i| coin_reports[i].script_match)
            .count();
        // A factory needs real evidence: anomalous graduation rate and at least
        // one script marker somewhere in the group.
        let any_marker = coin_ids.iter().any(|&i| !coin_reports[i].flags.is_empty());
        if lift < 5.0 || !any_marker {
            continue;
        }
        let id = factories.len();
        for c in &gset {
            creator_factory.insert(*c, id);
        }
        factories.push(build_factory(
            id,
            &gset,
            &coin_ids,
            ds,
            &mut coin_reports,
            &coin_spray,
            &trades_by_mint,
            &funded_by,
            &first_funding,
            &ignore,
            cfg,
            grad,
            rate,
            lift,
            matches,
        ));
    }

    let mut creator_reports: Vec<CreatorReport> = per_creator
        .into_iter()
        .map(|(creator, (n, g, m))| {
            let rate = g as f64 / n as f64;
            CreatorReport {
                creator,
                coins: n,
                graduated: g,
                grad_rate: rate,
                lift: rate / cfg.baseline_grad_rate.max(1e-9),
                script_matches: m,
                factory_id: creator_factory.get(&creator).copied(),
            }
        })
        .collect();
    creator_reports.sort_by(|a, b| {
        (b.script_matches, b.graduated, b.coins).cmp(&(a.script_matches, a.graduated, a.coins))
    });
    factories.sort_by(|a, b| b.score.cmp(&a.score));
    Report {
        coins: coin_reports,
        creators: creator_reports,
        factories,
    }
}

fn analyze_coin(
    c: &Coin,
    trades: &[&Trade],
    dists: Option<&Vec<&Distribution>>,
    cfg: &Config,
) -> (CoinReport, FxHashSet<Pubkey>) {
    // Graduation: CompleteEvent timestamp, else the trade that drained the curve.
    let completing = trades
        .iter()
        .find(|t| t.is_buy && t.real_token_reserves == 0);
    let grad_ts = c.graduated_ts.or(completing.map(|t| t.ts));
    let graduated = grad_ts.is_some();
    let secs_to_graduate = grad_ts.map(|g| (g - c.created_ts).max(0));

    let dev_buy: u64 = trades
        .iter()
        .filter(|t| {
            t.is_buy && t.user == c.creator && t.ts - c.created_ts <= cfg.dev_buy_window_secs
        })
        .map(|t| t.sol_lamports)
        .sum();

    let pusher_trade = completing.copied().or_else(|| {
        grad_ts.and_then(|g| trades.iter().rev().find(|t| t.is_buy && t.ts <= g).copied())
    });
    let (pusher, pusher_sol) = match pusher_trade {
        Some(t) => (Some(t.user), sol(t.sol_lamports as i128)),
        None => (None, 0.0),
    };

    // Dev spray: aggregate creator -> others token transfers in the window.
    let mut spray: FxHashMap<Pubkey, u64> = FxHashMap::default();
    if let Some(ds) = dists {
        for d in ds {
            if d.from == c.creator && d.ts - c.created_ts <= cfg.spray_window_secs {
                for (w, a) in &d.recipients {
                    if *w != c.creator {
                        *spray.entry(*w).or_default() += a;
                    }
                }
            }
        }
    }
    let spray_total: u64 = spray.values().sum();
    let spray_frac = spray_total as f64 / TOKEN_SUPPLY_RAW as f64;

    let buyers: FxHashSet<Pubkey> = trades.iter().filter(|t| t.is_buy).map(|t| t.user).collect();
    let creator_fees: u64 = trades.iter().map(|t| t.creator_fee).sum();

    let mut flags = Vec::new();
    if sol(dev_buy as i128) >= cfg.dev_buy_min_sol {
        flags.push(Flag::DevLargeBuy);
    }
    if secs_to_graduate.is_some_and(|s| s <= cfg.fast_grad_secs) {
        flags.push(Flag::FastGraduation);
    }
    if graduated && pusher.is_some_and(|p| p != c.creator) {
        flags.push(Flag::ExternalPusher);
    }
    let spray_hit =
        spray.len() >= cfg.spray_min_recipients && spray_frac >= cfg.spray_min_supply_frac;
    if spray_hit {
        flags.push(Flag::DevSpray);
    }
    let script_match = graduated && flags.len() >= 3;
    let spray_set: FxHashSet<Pubkey> = if spray_hit {
        spray.keys().copied().collect()
    } else {
        FxHashSet::default()
    };
    (
        CoinReport {
            mint: c.mint,
            symbol: c.symbol.clone(),
            creator: c.creator,
            created_ts: c.created_ts,
            graduated,
            secs_to_graduate,
            dev_buy_sol: sol(dev_buy as i128),
            pusher,
            pusher_sol,
            spray_recipients: spray.len(),
            spray_supply_frac: spray_frac,
            buyers: buyers.len(),
            trades: trades.len(),
            creator_fees_sol: sol(creator_fees as i128),
            flags,
            script_match,
        },
        spray_set,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_factory(
    id: usize,
    creators: &FxHashSet<Pubkey>,
    coin_ids: &[usize],
    ds: &Dataset,
    coin_reports: &mut [CoinReport],
    coin_spray: &[FxHashSet<Pubkey>],
    trades_by_mint: &FxHashMap<Pubkey, Vec<&Trade>>,
    funded_by: &FxHashMap<Pubkey, FxHashMap<Pubkey, u64>>,
    first_funding: &FxHashMap<Pubkey, &Funding>,
    ignore: &FxHashSet<Pubkey>,
    cfg: &Config,
    grad: usize,
    rate: f64,
    lift: f64,
    matches: usize,
) -> FactoryReport {
    // core insiders
    let mut core: FxHashSet<Pubkey> = creators.clone();
    let mut pusher_count: FxHashMap<Pubkey, usize> = FxHashMap::default();
    let mut spray_all: FxHashSet<Pubkey> = FxHashSet::default();
    for &i in coin_ids {
        if let Some(p) = coin_reports[i].pusher {
            if p != coin_reports[i].creator && !ignore.contains(&p) {
                core.insert(p);
                *pusher_count.entry(p).or_default() += 1;
            }
        }
        spray_all.extend(coin_spray[i].iter().filter(|w| !ignore.contains(w)));
    }
    core.extend(spray_all.iter().copied());
    let mut shared_pushers: Vec<Pubkey> = pusher_count
        .into_iter()
        .filter(|(_, n)| *n >= 2)
        .map(|(p, _)| p)
        .collect();
    shared_pushers.sort_unstable();

    // all wallets that traded the factory's coins
    let mut traders: FxHashSet<Pubkey> = FxHashSet::default();
    for &i in coin_ids {
        if let Some(ts) = trades_by_mint.get(&ds.coins[i].mint) {
            traders.extend(ts.iter().map(|t| t.user));
        }
    }

    // funders: those who topped up core insiders, or fan out to many traders
    let mut funders: FxHashMap<Pubkey, FxHashSet<Pubkey>> = FxHashMap::default();
    for w in &core {
        if let Some(f) = first_funding.get(w) {
            funders.entry(f.funder).or_default();
        }
    }
    let mut funder_reports: Vec<FunderReport> = Vec::new();
    let mut funded_insiders: FxHashSet<Pubkey> = FxHashSet::default();
    for (f, _) in funders.iter().map(|(k, v)| (*k, v)).collect::<Vec<_>>() {
        if let Some(wallets) = funded_by.get(&f) {
            let hit: Vec<(&Pubkey, &u64)> = wallets
                .iter()
                .filter(|(w, _)| traders.contains(w))
                .collect();
            if hit.len() >= cfg.funder_min_wallets {
                funded_insiders.extend(hit.iter().map(|(w, _)| **w));
                funder_reports.push(FunderReport {
                    funder: f,
                    wallets_funded: hit.len(),
                    lamports_sent: hit.iter().map(|(_, a)| **a).sum(),
                    balance_lamports: None,
                });
            }
        }
    }
    funder_reports.sort_by(|a, b| b.wallets_funded.cmp(&a.wallets_funded));
    funded_insiders.retain(|w| !core.contains(w));

    // Mark coins whose pusher/creator share a funder with another factory wallet.
    for &i in coin_ids {
        let r = &mut coin_reports[i];
        let cf = first_funding.get(&r.creator).map(|f| f.funder);
        let pf = r
            .pusher
            .and_then(|p| first_funding.get(&p).map(|f| f.funder));
        let shared = match (cf, pf) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        } || cf.is_some_and(|f| funder_reports.iter().any(|fr| fr.funder == f));
        if shared && !r.flags.contains(&Flag::SharedFunder) {
            r.flags.push(Flag::SharedFunder);
        }
    }

    // P&L
    let mut pnl: FxHashMap<Pubkey, (i128, i128)> = FxHashMap::default(); // wallet -> (spent, received)
    let mut fees: u64 = 0;
    for &i in coin_ids {
        if let Some(ts) = trades_by_mint.get(&ds.coins[i].mint) {
            for t in ts {
                let e = pnl.entry(t.user).or_default();
                let v = signed_cost(t);
                if v < 0 {
                    e.0 += -v
                } else {
                    e.1 += v
                }
                fees += t.creator_fee;
            }
        }
    }
    let mut core_p = Pnl::default();
    let mut funded_p = Pnl::default();
    let (mut victims, mut at_loss, mut loss) = (0usize, 0usize, 0i128);
    for (w, (s, r)) in &pnl {
        let bucket = if core.contains(w) {
            Some(&mut core_p)
        } else if funded_insiders.contains(w) {
            Some(&mut funded_p)
        } else {
            None
        };
        match bucket {
            Some(b) => {
                b.wallets += 1;
                b.spent_sol += sol(*s);
                b.received_sol += sol(*r);
            }
            None => {
                victims += 1;
                if r < s {
                    at_loss += 1;
                    loss += s - r;
                }
            }
        }
    }
    for b in [&mut core_p, &mut funded_p] {
        b.net_sol = b.received_sol - b.spent_sol;
    }
    let creator_fees_sol = sol(fees as i128);
    let profit = core_p.net_sol + funded_p.net_sol + creator_fees_sol;

    let secs: Vec<i64> = coin_ids
        .iter()
        .filter_map(|&i| coin_reports[i].secs_to_graduate)
        .collect();
    let avg = (!secs.is_empty()).then(|| secs.iter().sum::<i64>() as f64 / secs.len() as f64);

    // Heuristic 0-100 score: anomaly + script evidence + insider profit + funders.
    let mut score = 0u32;
    score += (lift.min(30.0) / 30.0 * 35.0) as u32;
    score += ((matches as f64 / coin_ids.len() as f64) * 30.0) as u32;
    if profit > 0.0 {
        score += 15
    }
    if !funder_reports.is_empty() {
        score += 10
    }
    if !shared_pushers.is_empty() {
        score += 10
    }
    let mut cs: Vec<Pubkey> = creators.iter().copied().collect();
    cs.sort_unstable();
    FactoryReport {
        id,
        creators: cs,
        coins: coin_ids.len(),
        graduated: grad,
        grad_rate: rate,
        lift,
        avg_secs_to_graduate: avg,
        script_matches: matches,
        shared_pushers,
        spray_recipients: spray_all.len(),
        funders: funder_reports,
        core_insiders: core_p,
        funded_insiders: funded_p,
        creator_fees_sol,
        factory_profit_sol: profit,
        victims,
        victims_at_loss: at_loss,
        victims_loss_sol: sol(loss),
        score: score.min(100),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::{k, scenario};

    #[test]
    fn detects_factory_and_pnl() {
        let rep = analyze(&scenario(), &Config::default());
        assert_eq!(rep.coins.len(), 4);
        assert!(rep
            .coins
            .iter()
            .all(|c| c.script_match && c.flags.contains(&Flag::DevSpray)));
        assert_eq!(rep.factories.len(), 1, "shared pusher merges both devs");
        let f = &rep.factories[0];
        assert_eq!((f.coins, f.graduated, f.creators.len()), (4, 4, 2));
        assert_eq!(f.shared_pushers, vec![k(210)]);
        assert_eq!((f.victims, f.victims_at_loss), (30, 30));
        assert!(f.victims_loss_sol > 0.0 && f.score > 60);
        assert!(f.creator_fees_sol > 0.0);
    }

    #[test]
    fn organic_creator_is_not_a_factory() {
        let mut ds = Dataset::default();
        for n in 0..20u8 {
            ds.coins.push(Coin {
                mint: k(n),
                creator: k(n),
                name: "".into(),
                symbol: "".into(),
                created_ts: 0,
                create_sig: "".into(),
                graduated_ts: None,
            });
        }
        let rep = analyze(&ds, &Config::default());
        assert!(rep.factories.is_empty());
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    /// `cargo test -p kanazawa-core --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn analyze_throughput() {
        let mut ds = Dataset::default();
        let (coins, per_coin) = (20_000u32, 100u32);
        let key = |n: u32| {
            let mut b = [0u8; 32];
            b[..4].copy_from_slice(&n.to_le_bytes());
            Pubkey(b)
        };
        for c in 0..coins {
            ds.coins.push(Coin {
                mint: key(c),
                creator: key(1_000_000 + c % 5000),
                name: "".into(),
                symbol: "".into(),
                created_ts: 0,
                create_sig: "".into(),
                graduated_ts: (c % 50 == 0).then_some(100),
            });
            for t in 0..per_coin {
                ds.trades.push(Trade {
                    sig: String::new(),
                    slot: t as u64,
                    mint: key(c),
                    user: key(2_000_000 + (c * 7 + t) % 300_000),
                    is_buy: t % 3 != 0,
                    sol_lamports: 1_000_000_000,
                    token_amount: 1,
                    ts: t as i64,
                    creator_fee: 1,
                    fee: 1,
                    real_token_reserves: 5,
                });
            }
        }
        let t0 = std::time::Instant::now();
        let r = analyze(&ds, &Config::default());
        println!(
            "{} coins / {} trades analyzed in {:?} ({} factories)",
            ds.coins.len(),
            ds.trades.len(),
            t0.elapsed(),
            r.factories.len()
        );
    }
}
