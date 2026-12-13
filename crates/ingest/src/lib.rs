//! Data acquisition: JSON-RPC client (standard Solana RPC, with Helius
//! `getTransactionsForAddress` fast path), live `logsSubscribe` watcher and the
//! scan pipelines that feed the store.
pub mod pipeline;
pub mod rpc;
pub mod watch;

pub use pipeline::{Opts, Scanner};
pub use rpc::Rpc;
