use futures_util::future::try_join3;
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout_at};

pub(super) struct Round<'a> {
    pub executable: &'a Path,
    pub day: i64,
    pub end: i64,
    pub deadline: Instant,
}

#[derive(Clone, Copy)]
pub(super) enum Query<'a> {
    Account(&'static str),
    Candle {
        group: &'static str,
        symbol: &'a str,
    },
    CoinInfo,
    Ticker(&'a str),
    Batch(&'a [&'a str]),
}

impl Round<'_> {
    fn command(&self, query: Query, page: u32) -> Result<Command, &'static str> {
        let mut cmd = Command::new(self.executable);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let day = self.day.to_string();
        let end = self.end.to_string();
        let page = page.to_string();

        match query {
            Query::Account(key) => match key {
                "spot" => cmd.args(["spot", "get-account", "--omit-zero-balances", "true"]),
                "usds" => cmd.args(["futures-usds", "account-information-v3"]),
                "positions" => cmd.args(["futures-usds", "position-information-v3"]),
                "coin" => cmd.args(["futures-coin", "account-information"]),
                "coin_positions" => cmd.args(["futures-coin", "position-information"]),
                "funding" => cmd.args(["wallet", "funding-wallet"]),
                "wallets" => cmd
                    .args(["wallet", "query-user-wallet-balance"])
                    .args(["--quote-asset", "USDT"]),
                "earn" | "locked" => {
                    let op = if key == "earn" {
                        "get-flexible-product-position"
                    } else {
                        "get-locked-product-position"
                    };
                    cmd.args(["simple-earn", op])
                        .args(["--current", &page, "--size", "100"])
                }
                "u_fees" => cmd
                    .args(["futures-usds", "get-income-history"])
                    .args(["--income-type", "FUNDING_FEE"])
                    .args(["--start-time", &day, "--end-time", &end])
                    .args(["--page", &page, "--limit", "1000"]),
                // CLI 的币本位流水模型不能解析数字 tranId。
                "c_fees" => cmd
                    .args(["request", "--signed", "GET"])
                    .arg("https://dapi.binance.com/dapi/v1/income")
                    .args(["--incomeType", "FUNDING_FEE"])
                    .args(["--startTime", &day, "--endTime", &end])
                    .args(["--page", &page, "--limit", "1000"]),
                _ => return Err("拒绝非白名单命令"),
            },
            Query::CoinInfo => cmd.args(["futures-coin", "exchange-information"]),
            Query::Candle {
                group: group @ ("futures-usds" | "futures-coin"),
                symbol,
            } => cmd
                .args([group, "mark-price-kline-candlestick-data"])
                .args(["--symbol", symbol, "--interval", "1m"])
                .args([
                    "--start-time",
                    &day,
                    "--end-time",
                    &(self.day + 59_999).to_string(),
                ])
                .args(["--limit", "1"]),
            Query::Candle { .. } => return Err("拒绝非白名单命令"),
            Query::Ticker(asset) => cmd
                .args(["spot", "ticker-trading-day"])
                .arg("--symbol")
                .arg(format!("{asset}USDT"))
                .args(["--time-zone", "0:00"]),
            Query::Batch(assets) => {
                cmd.args(["spot", "ticker-trading-day"]);
                for asset in assets {
                    cmd.arg("--symbols").arg(format!("{asset}USDT"));
                }
                cmd.args(["--time-zone", "0:00"])
            }
        };
        Ok(cmd)
    }

    pub async fn fetch(&self, query: Query<'_>) -> Result<Value, String> {
        let Query::Account(key) = query else {
            return self.call(query, 1).await;
        };
        if !matches!(key, "earn" | "locked" | "u_fees" | "c_fees") {
            return super::account(key, self.call(query, 1).await?);
        }

        let mut rows = Vec::new();
        for page in 1..=100 {
            let mut data = self.call(query, page).await?;
            let bad_page = "分页响应结构异常";
            let (batch, done) = if matches!(key, "earn" | "locked") {
                let total = data["total"]
                    .as_u64()
                    .or_else(|| data["total"].as_str()?.parse().ok())
                    .ok_or(bad_page)?;
                let batch = data
                    .get_mut("rows")
                    .and_then(Value::as_array_mut)
                    .ok_or(bad_page)?;
                let done = (rows.len() + batch.len()) as u64 >= total;
                (batch, done)
            } else {
                let batch = data.as_array_mut().ok_or(bad_page)?;
                let done = batch.len() < 1000;
                (batch, done)
            };
            if !done && batch.is_empty() {
                break;
            }
            rows.append(batch);
            if done {
                return super::account(key, Value::Array(rows));
            }
        }
        Err("分页未完成，不使用不完整余额或流水".into())
    }

    async fn call(&self, query: Query<'_>, page: u32) -> Result<Value, String> {
        let mut cmd = self.command(query, page)?;
        for attempt in 0..3 {
            if Instant::now() >= self.deadline {
                return Err("本轮刷新超时".into());
            }
            let limit = self.deadline.min(Instant::now() + Duration::from_secs(8));
            match run(&mut cmd, limit).await {
                Ok(data) => return Ok(data),
                Err(Failure::InvalidSymbol) if matches!(query, Query::Batch(_)) => {
                    return Ok(Value::Array(vec![]));
                }
                Err(Failure::InvalidSymbol) => return Err("交易对或批量参数无效".into()),
                Err(Failure::Permanent(message)) => return Err(message),
                Err(Failure::Transient(reason)) => {
                    if attempt == 2 {
                        return Err(format!("{reason}（已重试两次）"));
                    }
                    let jitter = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .subsec_nanos()
                        % 201;
                    let delay = Duration::from_millis([300, 1000][attempt] + u64::from(jitter));
                    sleep(delay.min(self.deadline.saturating_duration_since(Instant::now()))).await;
                }
            }
        }
        unreachable!()
    }
}

#[derive(Debug, PartialEq)]
enum Failure {
    InvalidSymbol,
    Permanent(String),
    Transient(String),
}

async fn run(command: &mut Command, deadline: Instant) -> Result<Value, Failure> {
    let mut child = command
        .spawn()
        .map_err(|_| Failure::Permanent("无法启动 binance-cli".into()))?;
    let mut stdout = child.stdout.take().expect("CLI 标准输出已重定向");
    let mut stderr = child.stderr.take().expect("CLI 标准错误已重定向");
    let mut output = Vec::new();
    let mut error = Vec::new();
    let pending = try_join3(
        child.wait(),
        stdout.read_to_end(&mut output),
        stderr.read_to_end(&mut error),
    );
    let (status, _, _) = match timeout_at(deadline, pending).await {
        Ok(Ok(result)) => result,
        other => {
            // kill().await 同时回收子进程，避免短生命周期的 runtime 关闭时留下僵尸进程。
            let _ = child.kill().await;
            return Err(Failure::Transient(
                if other.is_err() {
                    "请求超时"
                } else {
                    "读取 CLI 响应失败"
                }
                .into(),
            ));
        }
    };
    if !status.success() {
        return Err(cli_failure(&String::from_utf8_lossy(&error)));
    }
    parse(&output)
}

fn parse(output: &[u8]) -> Result<Value, Failure> {
    let data: Value = serde_json::from_slice(output)
        .map_err(|_| Failure::Transient("接口未返回有效 JSON".into()))?;
    if data.is_null() {
        return Err(Failure::Permanent("接口返回空值".into()));
    }
    let Some(code) = data.get("code") else {
        return Ok(data);
    };
    let code = code
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| code.to_string());
    let digits = code.strip_prefix('-').unwrap_or(&code);
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Failure::Permanent("接口错误码异常".into()));
    }
    match code.as_str() {
        "0" | "200" => Ok(data),
        "-1121" => Err(Failure::InvalidSymbol),
        "-1000" | "-1001" | "-1007" | "-1008" | "-1021" | "500" | "502" | "503" | "504" => {
            Err(Failure::Transient(format!("接口错误码 {code}")))
        }
        _ => Err(Failure::Permanent(format!("接口错误码 {code}"))),
    }
}

fn cli_failure(stderr: &str) -> Failure {
    use Failure::*;
    let lower = stderr.to_lowercase();
    let message = lower
        .split("https://")
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    let contains = |words: &[&str]| words.iter().any(|w| message.contains(w));
    let has_code = |codes: &[&str]| {
        message
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|code| codes.contains(&code))
    };
    if contains(&[
        "invalid symbol",
        "illegal characters found in parameter 'symbols'",
    ]) {
        InvalidSymbol
    } else if contains(&["too many requests", "rate limit", "ip banned"])
        || has_code(&["429", "418", "1003"])
    {
        Permanent("请求受限，稍后再试".into())
    } else if contains(&[
        "invalid api",
        "signature for this request",
        "unauthorized",
        "forbidden",
    ]) || has_code(&["401", "403", "2015", "1022"])
    {
        Permanent("鉴权或权限错误".into())
    } else if contains(&["recvwindow", "-1021"]) {
        Transient("请求时间戳超窗".into())
    } else if contains(&[
        "bad gateway",
        "service unavailable",
        "internal server error",
    ]) || has_code(&["500", "502", "503", "504"])
    {
        Transient("服务暂时不可用".into())
    } else if contains(&[
        "error sending request",
        "timeout",
        "timed out",
        "connection",
        "fetch",
        "unexpected eof",
        "broken pipe",
        "dns",
        "error decoding response",
    ]) {
        Transient("网络请求失败".into())
    } else {
        Permanent("CLI 查询失败".into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{Client, DAY_MS, Data};
    use serde_json::json;

    fn fixture() -> Round<'static> {
        Round {
            executable: Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/recovery-cli"
            )),
            day: 0,
            end: 123,
            deadline: Instant::now() + Duration::from_secs(5),
        }
    }

    fn check(future: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn errors_are_redacted_and_only_transient_errors_retry() {
        assert_eq!(
            cli_failure("error sending request https://example/429?signature=secret"),
            Failure::Transient("网络请求失败".into())
        );
        assert_eq!(
            cli_failure("Invalid API-key ?signature=502"),
            Failure::Permanent("鉴权或权限错误".into())
        );
        assert!(matches!(
            cli_failure("429 Too many requests"),
            Failure::Permanent(_)
        ));
        assert!(matches!(
            parse(br#"{"code":-1021}"#),
            Err(Failure::Transient(_))
        ));
        assert!(matches!(
            parse(br#"{"code":-2015}"#),
            Err(Failure::Permanent(_))
        ));
        assert_eq!(
            parse(br#"{"code":"secret"}"#),
            Err(Failure::Permanent("接口错误码异常".into()))
        );
    }

    #[test]
    fn transient_errors_exhaust_two_retries() {
        check(async {
            let error = fixture().fetch(Query::Ticker("RETRY")).await.unwrap_err();
            assert_eq!(error, "网络请求失败（已重试两次）");
        });
    }

    #[test]
    fn only_allowlisted_queries_and_signed_get() {
        let round = fixture();
        assert!(round.command(Query::Account("new-order"), 1).is_err());
        let cmd = round.command(Query::Account("c_fees"), 2).unwrap();
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            [
                "request",
                "--signed",
                "GET",
                "https://dapi.binance.com/dapi/v1/income",
                "--incomeType",
                "FUNDING_FEE",
                "--startTime",
                "0",
                "--endTime",
                "123",
                "--page",
                "2",
                "--limit",
                "1000",
            ]
        );
    }

    #[test]
    fn incomplete_pages_and_malformed_positions_are_unavailable() {
        check(async {
            let round = fixture();
            assert_eq!(
                round.fetch(Query::Account("earn")).await.unwrap(),
                json!([{"asset":"BTC"},{"asset":"ETH"}])
            );
            assert!(
                round
                    .fetch(Query::Account("locked"))
                    .await
                    .unwrap_err()
                    .contains("分页未完成")
            );
            assert!(crate::account("positions", json!([{"symbol":"ETHUSDT"}])).is_err());
            assert!(crate::account("spot", json!({})).is_err());
        });
    }

    #[test]
    fn partial_batches_requery_only_gaps_and_rate_limits_stop_fanout() {
        check(async {
            for (asset, btc, other) in
                [("ETH", "15", "20"), ("MISS", "20", "20"), ("LIMIT", "", "")]
            {
                let data = json!({"spot":{"balances":[{"asset":asset}]}});
                let mut warnings = vec![];
                let market = fixture()
                    .market(&data, &mut Data::new(), &mut warnings)
                    .await;
                assert_eq!(market["BTC"]["lastPrice"].as_str().unwrap_or_default(), btc);
                assert_eq!(
                    market[asset]["lastPrice"].as_str().unwrap_or_default(),
                    other
                );
                assert_eq!(warnings.is_empty(), asset != "LIMIT");
            }
        });
    }

    #[test]
    fn only_same_day_valid_openings_are_cached() {
        let mut client = Client::new(fixture().executable.into());
        let data = json!({"positions":[{"symbol":"BTCUSDT"}]});
        check(async {
            let mut round = fixture();
            let key = "futures-usds:BTCUSDT";
            round.market(&data, &mut client.openings, &mut vec![]).await;
            assert_eq!(client.openings[key], json!([[0, "12"]]));
            round.executable = Path::new("/usr/bin/false");
            let cached = round.market(&data, &mut client.openings, &mut vec![]).await;
            assert_eq!(cached[key], json!([[0, "12"]]));

            let mut next_day = fixture();
            next_day.day = DAY_MS;
            let market = next_day.market(&data, &mut Data::new(), &mut vec![]).await;
            assert!(market[key].is_null());
        });
        client.opening_day = Some(0);
        client.collect(DAY_MS);
        assert!(client.openings.is_empty());
    }

    #[test]
    fn expired_round_and_timed_out_child() {
        check(async {
            let mut round = fixture();
            round.deadline = Instant::now();
            assert_eq!(
                round.fetch(Query::Ticker("BTC")).await.unwrap_err(),
                "本轮刷新超时"
            );
            let mut cmd = Command::new("/bin/sleep");
            cmd.arg("10").stdout(Stdio::piped()).stderr(Stdio::piped());
            assert_eq!(
                run(&mut cmd, Instant::now() + Duration::from_millis(50)).await,
                Err(Failure::Transient("请求超时".into()))
            );
        });
    }
}
