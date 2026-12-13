use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use kanazawa_core::detect::{analyze, Config, FactoryReport, Report};
use kanazawa_core::tx::{parse_tx, RawTx};
use kanazawa_core::Pubkey;
use kanazawa_ingest::{pipeline, watch, Opts, Rpc, Scanner};
use kanazawa_store::Store;

#[derive(Parser)]
#[command(
    name = "kanazawa",
    about = "pump.fun memecoin-factory detection, tracking and monitoring"
)]
struct Cli {
    /// Turso/SQLite database file.
    #[arg(
        long,
        global = true,
        env = "KANAZAWA_DB",
        default_value = "kanazawa.db"
    )]
    db: String,
    /// Solana JSON-RPC URL (Helius URLs enable the fast history path).
    #[arg(
        long,
        global = true,
        env = "KANAZAWA_RPC",
        default_value = "https://api.mainnet-beta.solana.com"
    )]
    rpc: String,
    #[arg(long, global = true, default_value_t = 16)]
    concurrency: usize,
    /// getTransaction calls per JSON-RPC batch (use 1 on providers without batching).
    #[arg(long, global = true, default_value_t = 20)]
    batch: usize,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ingest creators (dev wallets) and/or mints, with all their coins' trades.
    Scan {
        #[arg(long)]
        creator: Vec<String>,
        #[arg(long)]
        mint: Vec<String>,
        #[arg(long, default_value_t = 1000)]
        creator_txs: usize,
        #[arg(long, default_value_t = 5000)]
        mint_txs: usize,
        /// Trace funders of this many top-volume wallets (0 = off).
        #[arg(long, default_value_t = 100)]
        deep_wallets: usize,
    },
    /// Run detection over the database.
    Analyze {
        #[arg(long)]
        json: bool,
        /// Look up current SOL balances of factory funders.
        #[arg(long)]
        balances: bool,
        /// Wallets to ignore for clustering (exchanges, routers). Repeatable.
        #[arg(long)]
        ignore: Vec<String>,
        #[arg(long, default_value_t = 0.01)]
        baseline: f64,
        #[arg(long, default_value_t = 20.0)]
        dev_buy_sol: f64,
        #[arg(long, default_value_t = 180)]
        fast_secs: i64,
        #[arg(long, default_value_t = 5)]
        spray_wallets: usize,
        #[arg(long, default_value_t = 3)]
        min_coins: usize,
    },
    /// Live monitor of pump.fun launches (needs a websocket RPC URL).
    Watch {
        #[arg(long, env = "KANAZAWA_WS")]
        ws: String,
        #[arg(long, default_value_t = 3)]
        min_coins: u32,
        #[arg(long, default_value_t = 0.3)]
        min_rate: f64,
    },
    /// Print the synthetic demo scenario's report as JSON (fixture, not real wallets).
    Demo,
    /// Import getTransaction JSON results (one per line) from a file.
    Import { file: String },
}

fn pks(v: &[String]) -> Result<Vec<Pubkey>> {
    v.iter()
        .map(|s| s.parse().map_err(|e| anyhow::anyhow!("{e}")))
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let store = Store::open(&cli.db).await?;
    match cli.cmd {
        Cmd::Scan {
            creator,
            mint,
            creator_txs,
            mint_txs,
            deep_wallets,
        } => {
            if creator.is_empty() && mint.is_empty() {
                bail!("give --creator and/or --mint");
            }
            let rpc = Rpc::new(&cli.rpc, cli.concurrency, cli.batch)?;
            let log = |s: String| eprintln!("{s}");
            let sc = Scanner {
                rpc: &rpc,
                store: &store,
                opts: Opts {
                    creator_txs,
                    mint_txs,
                    deep_wallets,
                    ..Opts::default()
                },
                log: &log,
            };
            for c in pks(&creator)? {
                sc.scan_creator(&c).await?;
            }
            for m in pks(&mint)? {
                sc.scan_mint(&m).await?;
            }
            sc.deep_funding().await?;
            eprintln!("done; run `kanazawa analyze`");
        }
        Cmd::Analyze {
            json,
            balances,
            ignore,
            baseline,
            dev_buy_sol,
            fast_secs,
            spray_wallets,
            min_coins,
        } => {
            let ds = store.load_dataset().await?;
            let cfg = Config {
                baseline_grad_rate: baseline,
                dev_buy_min_sol: dev_buy_sol,
                fast_grad_secs: fast_secs,
                spray_min_recipients: spray_wallets,
                min_factory_coins: min_coins,
                ignore: pks(&ignore)?,
                ..Config::default()
            };
            let t0 = std::time::Instant::now();
            let mut rep = analyze(&ds, &cfg);
            let took = t0.elapsed();
            if balances {
                let rpc = Rpc::new(&cli.rpc, cli.concurrency, cli.batch)?;
                pipeline::enrich_balances(&rpc, &mut rep).await;
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                print_report(&rep);
                eprintln!(
                    "analyzed {} coins / {} trades in {:?}",
                    ds.coins.len(),
                    ds.trades.len(),
                    took
                );
            }
        }
        Cmd::Watch {
            ws,
            min_coins,
            min_rate,
        } => {
            let rpc = Rpc::new(&cli.rpc, cli.concurrency, cli.batch)?;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<watch::Alert>();
            let cfg = watch::WatchCfg {
                min_coins,
                min_rate,
                ..Default::default()
            };
            let printer = tokio::spawn(async move {
                while let Some(a) = rx.recv().await {
                    println!("[{}] creator {} — {}", a.kind, a.creator.short(), a.message);
                }
            });
            tokio::select! {
                r = watch::run(&rpc, &ws, &store, cfg, tx) => r?,
                _ = tokio::signal::ctrl_c() => {}
            }
            printer.abort();
        }
        Cmd::Demo => {
            let rep = analyze(&kanazawa_core::demo::scenario(), &Config::default());
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Cmd::Import { file } => {
            let text = std::fs::read_to_string(&file)?;
            let parsed: Vec<_> = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| serde_json::from_str::<RawTx>(l).ok())
                .filter_map(|r| parse_tx(&r))
                .collect();
            store.save(&parsed).await?;
            eprintln!("imported {} transactions", parsed.len());
        }
    }
    Ok(())
}

fn print_report(r: &Report) {
    if r.factories.is_empty() {
        println!(
            "No factories detected ({} coins, {} creators).",
            r.coins.len(),
            r.creators.len()
        );
    }
    for f in &r.factories {
        print_factory(f);
    }
    println!("\nTop creators (script matches, graduations):");
    for c in r.creators.iter().take(15) {
        println!(
            "  {}  coins {:>3}  grad {:>3} ({:>5.1}%, {:>5.1}x baseline)  script {:>3}  factory {}",
            c.creator,
            c.coins,
            c.graduated,
            c.grad_rate * 100.0,
            c.lift,
            c.script_matches,
            c.factory_id.map_or("-".into(), |i| format!("#{i}")),
        );
    }
}

fn print_factory(f: &FactoryReport) {
    println!("\n=== Factory #{}  score {}/100 ===", f.id, f.score);
    println!(
        "creators: {}",
        f.creators
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "{} coins, {} graduated ({:.0}%, {:.0}x baseline), {} match the full script, avg time-to-grad {}",
        f.coins, f.graduated, f.grad_rate * 100.0, f.lift, f.script_matches,
        f.avg_secs_to_graduate.map_or("n/a".into(), |s| format!("{s:.0}s")),
    );
    if !f.shared_pushers.is_empty() {
        println!(
            "shared pusher wallets: {}",
            f.shared_pushers
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    println!("dev-spray recipients: {}", f.spray_recipients);
    println!(
        "factory profit: {:+.2} SOL (core insiders {:+.2} [{} wallets], funded insiders {:+.2} [{} wallets], creator fees {:.2})",
        f.factory_profit_sol, f.core_insiders.net_sol, f.core_insiders.wallets,
        f.funded_insiders.net_sol, f.funded_insiders.wallets, f.creator_fees_sol,
    );
    println!(
        "victims: {} wallets, {} got back less than they spent (total loss {:.2} SOL)",
        f.victims, f.victims_at_loss, f.victims_loss_sol
    );
    for x in f.funders.iter().take(10) {
        println!(
            "  funder {}: topped up {} wallets ({:.1} SOL){}",
            x.funder,
            x.wallets_funded,
            x.lamports_sent as f64 / 1e9,
            x.balance_lamports.map_or(String::new(), |b| format!(
                ", still holds {:.1} SOL",
                b as f64 / 1e9
            )),
        );
    }
}
