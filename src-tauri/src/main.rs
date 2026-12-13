#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use kanazawa_core::detect::{analyze, Config, Report};
use kanazawa_ingest::{pipeline, watch, Opts, Rpc, Scanner};
use kanazawa_store::Store;
use serde::Deserialize;
use std::sync::Arc;
use tauri::{Emitter, State};
use tokio::sync::Mutex;

struct App {
    store: Arc<Store>,
    watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Settings {
    rpc: String,
    ws: String,
    ignore: Vec<String>,
    baseline: Option<f64>,
    dev_buy_sol: Option<f64>,
    fast_secs: Option<i64>,
    spray_wallets: Option<usize>,
    balances: bool,
}

fn cfg(s: &Settings) -> Result<Config, String> {
    let mut c = Config::default();
    if let Some(v) = s.baseline {
        c.baseline_grad_rate = v
    }
    if let Some(v) = s.dev_buy_sol {
        c.dev_buy_min_sol = v
    }
    if let Some(v) = s.fast_secs {
        c.fast_grad_secs = v
    }
    if let Some(v) = s.spray_wallets {
        c.spray_min_recipients = v
    }
    c.ignore = s
        .ignore
        .iter()
        .filter(|x| !x.trim().is_empty())
        .map(|x| x.trim().parse().map_err(|e| format!("{e}")))
        .collect::<Result<_, _>>()?;
    Ok(c)
}

fn rpc(s: &Settings) -> Result<Rpc, String> {
    let url = if s.rpc.is_empty() {
        "https://api.mainnet-beta.solana.com"
    } else {
        &s.rpc
    };
    Rpc::new(url, 16, 20).map_err(|e| e.to_string())
}

#[tauri::command]
async fn report(app: State<'_, App>, settings: Settings) -> Result<Report, String> {
    let ds = app.store.load_dataset().await.map_err(|e| e.to_string())?;
    let c = cfg(&settings)?;
    let mut rep = tokio::task::spawn_blocking(move || analyze(&ds, &c))
        .await
        .map_err(|e| e.to_string())?;
    if settings.balances {
        pipeline::enrich_balances(&rpc(&settings)?, &mut rep).await;
    }
    Ok(rep)
}

#[tauri::command]
fn demo_report() -> Report {
    analyze(&kanazawa_core::demo::scenario(), &Config::default())
}

/// `kind`: "creator" | "mint"
#[tauri::command]
async fn scan(
    app: State<'_, App>,
    window: tauri::Window,
    kind: String,
    address: String,
    settings: Settings,
) -> Result<String, String> {
    let pk = address.trim().parse().map_err(|e| format!("{e}"))?;
    let rpc = rpc(&settings)?;
    let w = window.clone();
    let log = move |s: String| {
        let _ = w.emit("scan-log", s);
    };
    let sc = Scanner {
        rpc: &rpc,
        store: &app.store,
        opts: Opts {
            deep_wallets: 100,
            ..Opts::default()
        },
        log: &log,
    };
    match kind.as_str() {
        "creator" => {
            sc.scan_creator(&pk).await.map_err(|e| e.to_string())?;
        }
        _ => {
            sc.scan_mint(&pk).await.map_err(|e| e.to_string())?;
        }
    }
    sc.deep_funding().await.map_err(|e| e.to_string())?;
    Ok("scan complete".into())
}

#[tauri::command]
async fn start_watch(
    app: State<'_, App>,
    window: tauri::Window,
    settings: Settings,
) -> Result<(), String> {
    let mut g = app.watcher.lock().await;
    if let Some(h) = g.take() {
        h.abort();
    }
    let rpc = rpc(&settings)?;
    let store = app.store.clone();
    let ws = settings.ws.clone();
    *g = Some(tokio::spawn(async move {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<watch::Alert>();
        let w = window.clone();
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                let _ = w.emit("alert", a);
            }
        });
        let _ = watch::run(&rpc, &ws, &store, watch::WatchCfg::default(), tx).await;
    }));
    Ok(())
}

#[tauri::command]
async fn stop_watch(app: State<'_, App>) -> Result<(), String> {
    if let Some(h) = app.watcher.lock().await.take() {
        h.abort();
    }
    Ok(())
}

fn main() {
    let rt = tokio::runtime::Runtime::new().expect("tokio");
    let db = std::env::var("KANAZAWA_DB").unwrap_or_else(|_| "kanazawa.db".into());
    let store = rt.block_on(Store::open(&db)).expect("open database");
    tauri::async_runtime::set(rt.handle().clone());
    tauri::Builder::default()
        .manage(App {
            store: Arc::new(store),
            watcher: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            report,
            demo_report,
            scan,
            start_watch,
            stop_watch
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri app");
}
