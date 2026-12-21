mod cli;

use cli::{Query, Round};
use coinx_core::{IGNORED, number};
use futures_util::{StreamExt, stream};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::Instant;

type Data = Map<String, Value>;
const DAY_MS: i64 = 86_400_000;
const ACCOUNTS: &[&str] = &[
    "spot",
    "usds",
    "positions",
    "coin",
    "coin_positions",
    "funding",
    "wallets",
    "earn",
    "locked",
    "u_fees",
    "c_fees",
];

pub struct Client {
    executable: PathBuf,
    openings: Data,
    opening_day: Option<i64>,
}

impl Client {
    pub fn new(executable: PathBuf) -> Self {
        Self {
            executable,
            openings: Data::new(),
            opening_day: None,
        }
    }

    pub fn collect(&mut self, now_ms: i64) -> (Value, Value, Vec<String>) {
        let day = now_ms.div_euclid(DAY_MS) * DAY_MS;
        if self.opening_day != Some(day) {
            self.openings.clear();
            self.opening_day = Some(day);
        }

        let round = Round {
            executable: &self.executable,
            day,
            end: now_ms,
            deadline: Instant::now() + Duration::from_secs(45),
        };
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return (json!({}), json!({}), vec!["无法启动查询".into()]);
        };

        rt.block_on(async {
            let mut warnings = vec![];
            let accounts = ACCOUNTS
                .iter()
                .map(|&key| (key.to_owned(), Query::Account(key)));
            let data = Value::Object(round.parallel(accounts, &mut warnings).await);
            let market = round.market(&data, &mut self.openings, &mut warnings).await;
            (data, Value::Object(market), warnings)
        })
    }
}

impl Round<'_> {
    async fn parallel<'a>(
        &self,
        jobs: impl IntoIterator<Item = (String, Query<'a>)>,
        warnings: &mut Vec<String>,
    ) -> Data {
        let mut results = stream::iter(jobs)
            .map(|(key, query)| async move { (key, self.fetch(query).await) })
            .buffer_unordered(4);
        let mut data = Data::new();
        while let Some((key, value)) = results.next().await {
            let value = value.unwrap_or_else(|reason| {
                warnings.push(format!("{key}：{reason}"));
                Value::Null
            });
            data.insert(key, value);
        }
        data
    }

    async fn market(&self, data: &Value, openings: &mut Data, warnings: &mut Vec<String>) -> Data {
        let mut assets = market_assets(data);
        let mut jobs = Vec::new();
        let mut market = Data::new();
        let mut seen = BTreeSet::new();
        for (key, group) in [
            ("positions", "futures-usds"),
            ("coin_positions", "futures-coin"),
        ] {
            let positions = data[key].as_array().map(Vec::as_slice).unwrap_or_default();
            if key == "coin_positions" && !positions.is_empty() {
                jobs.push(("coin_info".into(), Query::CoinInfo));
            }
            for row in positions {
                if let Some(asset) = row["marginAsset"].as_str().filter(|a| !a.is_empty()) {
                    assets.insert(asset);
                }
                let symbol = row["symbol"].as_str().expect("已校验持仓");
                if !seen.insert((group, symbol)) {
                    continue;
                }
                let name = format!("{group}:{symbol}");
                if let Some(candle) = openings.get(&name) {
                    market.insert(name, candle.clone());
                } else {
                    jobs.push((name, Query::Candle { group, symbol }));
                }
            }
        }

        let assets: Vec<_> = assets
            .into_iter()
            .filter(|a| *a != "USDT" && !IGNORED.contains(a))
            .collect();
        let mut batches = Vec::new();
        for (i, batch) in assets.chunks(100).enumerate() {
            if let [asset] = batch {
                jobs.push((asset.to_string(), Query::Ticker(asset)));
            } else {
                let label = format!("现货行情批次{}", i + 1);
                batches.push((label.clone(), batch));
                jobs.push((label, Query::Batch(batch)));
            }
        }
        market.extend(self.parallel(jobs, warnings).await);

        let mut singles = Vec::new();
        for (key, batch) in batches {
            let result = market.remove(&key).unwrap_or_default();
            for &asset in batch {
                let pair = format!("{asset}USDT");
                if result.is_null() {
                    // 断网或限频后不再放大为逐币请求。
                    market.insert(asset.into(), Value::Null);
                } else if let Some(row) = result.as_array().and_then(|rows| {
                    rows.iter()
                        .find(|r| r["symbol"] == pair && valid_ticker(r, self.day))
                }) {
                    market.insert(asset.into(), row.clone());
                } else {
                    singles.push((asset.to_owned(), Query::Ticker(asset)));
                }
            }
        }
        market.extend(self.parallel(singles, warnings).await);
        market.insert(
            "USDT".into(),
            json!({"lastPrice":"1","openPrice":"1","openTime":self.day}),
        );

        self.validate_market(&mut market, openings, warnings);
        market
    }

    fn validate_market(&self, market: &mut Data, openings: &mut Data, warnings: &mut Vec<String>) {
        for (key, value) in market {
            if value.is_null() {
                continue;
            }
            if key == "coin_info" {
                if !value["symbols"].is_array() {
                    *value = Value::Null;
                    warnings.push("币本位合约信息结构异常".into());
                }
                continue;
            }
            if key.contains(':') {
                if value[0][0] == self.day && positive(&value[0][1]) {
                    openings.insert(key.clone(), value.clone());
                    continue;
                }
            } else if valid_ticker(value, self.day)
                && value
                    .get("symbol")
                    .is_none_or(|s| *s == format!("{key}USDT"))
            {
                continue;
            }
            *value = Value::Null;
            warnings.push(format!("{key}：UTC 零点时间戳或价格无效"));
        }
    }
}

fn market_assets(data: &Value) -> BTreeSet<&str> {
    let mut assets = BTreeSet::from(["BTC"]);
    for key in [
        "spot", "usds", "coin", "earn", "locked", "funding", "u_fees", "c_fees",
    ] {
        for row in account_rows(key, &data[key]).unwrap_or_default() {
            let empty = match key {
                "coin" => zero(&row["marginBalance"]) && zero(&row["walletBalance"]),
                "usds" => zero(&row["marginBalance"]),
                _ => false,
            };
            if !empty && let Some(asset) = row["asset"].as_str() {
                assets.insert(asset);
            }
        }
    }
    assets
}

fn zero(value: &Value) -> bool {
    number(value).is_some_and(|n| n.is_zero())
}

fn positive(value: &Value) -> bool {
    number(value).is_some_and(|n| n > Default::default())
}

fn valid_ticker(ticker: &Value, day: i64) -> bool {
    ticker["openTime"] == day && positive(&ticker["lastPrice"]) && positive(&ticker["openPrice"])
}

fn account_rows<'a>(key: &str, data: &'a Value) -> Option<&'a [Value]> {
    let rows = match key {
        "spot" => &data["balances"],
        "coin" | "usds" => &data["assets"],
        _ => data,
    };
    rows.as_array().map(Vec::as_slice)
}

fn account(key: &str, mut value: Value) -> Result<Value, String> {
    let positions = matches!(key, "positions" | "coin_positions");
    let valid_name = |v: &Value| {
        v.as_str().is_some_and(|s| {
            !s.is_empty()
                && !s.starts_with('-')
                && !s.contains(|c: char| c == ':' || c.is_whitespace() || c.is_control())
        })
    };
    for row in account_rows(key, &value).ok_or("账户响应结构异常")? {
        if !row.is_object() {
            return Err("账户明细结构异常".into());
        }
        if positions {
            if !valid_name(&row["symbol"]) || number(&row["positionAmt"]).is_none() {
                return Err("持仓字段缺失".into());
            }
            if row["marginAsset"].as_str().is_some_and(|s| !s.is_empty())
                && !valid_name(&row["marginAsset"])
            {
                return Err("保证金币种异常".into());
            }
        } else if key != "wallets" && !valid_name(&row["asset"]) {
            return Err("币种字段缺失".into());
        }
    }
    if positions && let Some(rows) = value.as_array_mut() {
        rows.retain(|row| !zero(&row["positionAmt"]));
    }
    Ok(value)
}
