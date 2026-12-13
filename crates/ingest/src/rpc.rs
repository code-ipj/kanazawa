use anyhow::{anyhow, bail, Result};
use futures_util::{stream, StreamExt};
use kanazawa_core::tx::RawTx;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone)]
pub struct Rpc {
    http: reqwest::Client,
    url: String,
    /// Endpoint is Helius (enables `getTransactionsForAddress`).
    pub helius: bool,
    pub concurrency: usize,
    pub batch: usize,
}

#[derive(Deserialize)]
struct Resp<T> {
    result: Option<T>,
    error: Option<Value>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SigInfo {
    pub signature: String,
    pub slot: u64,
    pub block_time: Option<i64>,
    pub err: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gtfa {
    data: Vec<RawTx>,
    pagination_token: Option<String>,
}

impl Rpc {
    pub fn new(url: &str, concurrency: usize, batch: usize) -> Result<Self> {
        let http = reqwest::Client::builder()
            .gzip(true)
            .pool_max_idle_per_host(concurrency.max(4))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            http,
            helius: url.contains("helius-rpc.com") || url.contains("helius.xyz"),
            url: url.to_string(),
            concurrency: concurrency.max(1),
            batch: batch.max(1),
        })
    }

    async fn post<T: DeserializeOwned>(&self, body: &Value) -> Result<T> {
        let mut delay = 250u64;
        for attempt in 0..7 {
            let r = self.http.post(&self.url).json(body).send().await;
            match r {
                Ok(resp) if resp.status().is_success() => {
                    let txt = resp.bytes().await?;
                    // Rate-limit errors can arrive as 200 with an error object.
                    if txt.windows(6).any(|w| w == b"-32005")
                        || txt.windows(14).any(|w| w == b"Too many reque")
                    {
                        // fallthrough to retry
                    } else {
                        return Ok(serde_json::from_slice(&txt)?);
                    }
                }
                Ok(resp) if resp.status().as_u16() == 429 || resp.status().is_server_error() => {}
                Ok(resp) => bail!(
                    "rpc http {}: {}",
                    resp.status(),
                    resp.text().await.unwrap_or_default()
                ),
                Err(e) if attempt == 6 => return Err(e.into()),
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            delay = (delay * 2).min(8000);
        }
        bail!("rpc: retries exhausted")
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        let r: Resp<T> = self
            .post(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .await?;
        match (r.result, r.error) {
            (Some(v), _) => Ok(v),
            (None, Some(e)) => Err(anyhow!("rpc error: {e}")),
            _ => Err(anyhow!("rpc: empty result")),
        }
    }

    pub async fn balance(&self, addr: &str) -> Result<u64> {
        #[derive(Deserialize)]
        struct B {
            value: u64,
        }
        Ok(self
            .call::<B>("getBalance", json!([addr, {"commitment":"confirmed"}]))
            .await?
            .value)
    }

    pub async fn signatures(
        &self,
        addr: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SigInfo>> {
        let mut o = json!({"limit": limit.min(1000), "commitment": "confirmed"});
        if let Some(b) = before {
            o["before"] = json!(b);
        }
        self.call("getSignaturesForAddress", json!([addr, o])).await
    }

    /// Fetch many transactions: JSON-RPC batches, `concurrency` in flight.
    pub async fn transactions(&self, sigs: &[String]) -> Vec<RawTx> {
        let chunks: Vec<Vec<String>> = sigs.chunks(self.batch).map(|c| c.to_vec()).collect();
        stream::iter(chunks)
            .map(|chunk| async move {
                let reqs: Vec<Value> = chunk
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        json!({"jsonrpc":"2.0","id":i,"method":"getTransaction",
                          "params":[s,{"encoding":"json","commitment":"confirmed","maxSupportedTransactionVersion":0}]})
                    })
                    .collect();
                let body = if reqs.len() == 1 { reqs[0].clone() } else { Value::Array(reqs) };
                let out: Vec<RawTx> = if chunk.len() == 1 {
                    match self.post::<Resp<RawTx>>(&body).await {
                        Ok(r) => r.result.into_iter().collect(),
                        Err(_) => vec![],
                    }
                } else {
                    match self.post::<Vec<Resp<RawTx>>>(&body).await {
                        Ok(v) => v.into_iter().filter_map(|r| r.result).collect(),
                        Err(_) => vec![],
                    }
                };
                out
            })
            .buffer_unordered(self.concurrency)
            .flat_map(stream::iter)
            .collect()
            .await
    }

    /// Up to `max` full transactions touching `addr`.
    /// Helius: one `getTransactionsForAddress` call per 1000 txs (and `asc` support).
    /// Others: `getSignaturesForAddress` paging + batched `getTransaction`.
    pub async fn history(&self, addr: &str, max: usize, oldest_first: bool) -> Result<Vec<RawTx>> {
        if self.helius {
            let mut out = Vec::new();
            let mut token: Option<String> = None;
            while out.len() < max {
                let mut o = json!({
                    "transactionDetails":"full","encoding":"json","maxSupportedTransactionVersion":0,
                    "limit": (max - out.len()).min(1000), "commitment":"confirmed",
                    "sortOrder": if oldest_first {"asc"} else {"desc"},
                    "filters": {"status":"succeeded"}
                });
                if let Some(t) = &token {
                    o["paginationToken"] = json!(t);
                }
                let page: Gtfa = self
                    .call("getTransactionsForAddress", json!([addr, o]))
                    .await?;
                let done = page.data.is_empty() || page.pagination_token.is_none();
                out.extend(page.data);
                token = page.pagination_token;
                if done {
                    break;
                }
            }
            return Ok(out);
        }
        let sigs = self.signature_list(addr, max, oldest_first).await?;
        Ok(self.transactions(&sigs).await)
    }

    /// Signature list (newest first paging); for `oldest_first` pages to the end
    /// (bounded by `max * 1` pages of 1000) and returns the oldest `max`.
    pub async fn signature_list(
        &self,
        addr: &str,
        max: usize,
        oldest_first: bool,
    ) -> Result<Vec<String>> {
        let mut all: Vec<SigInfo> = Vec::new();
        let mut before: Option<String> = None;
        let cap_pages = if oldest_first {
            30
        } else {
            max.div_ceil(1000).max(1)
        };
        for _ in 0..cap_pages {
            let page = self.signatures(addr, before.as_deref(), 1000).await?;
            let n = page.len();
            before = page.last().map(|s| s.signature.clone());
            all.extend(page);
            if n < 1000 || (!oldest_first && all.len() >= max) {
                break;
            }
        }
        all.retain(|s| s.err.is_none());
        if oldest_first {
            let skip = all.len().saturating_sub(max);
            all.drain(..skip);
            all.reverse();
        } else {
            all.truncate(max);
        }
        Ok(all.into_iter().map(|s| s.signature).collect())
    }
}
