use coinx_core::{calculate, number};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn fixture() -> (Value, Value) {
    let data = json!({
        "spot": {"balances": []}, "earn": [], "locked": [], "funding": [],
        "usds": {"assets": []}, "coin": {"assets": []},
        "positions": [], "coin_positions": [], "u_fees": [], "c_fees": [],
        "wallets": [{"walletName":"Trading Bots", "balance":"0"}]
    });
    let market = json!({
        "USDT": {"lastPrice":"1", "openPrice":"1"},
        "BTC": {"lastPrice":"110", "openPrice":"100"},
        "DOGE": {"lastPrice":"0.1", "openPrice":"0.08"}
    });
    (data, market)
}

#[test]
fn parses_numeric_json_without_binary_rounding() {
    let raw: Value = serde_json::from_str("9007199254740993.25").unwrap();
    assert_eq!(number(&raw), Some(Decimal::new(900719925474099325, 2)));
    assert_eq!(number(&json!("1e-8")), Some(Decimal::new(1, 8)));
    for bad in [json!(null), json!("NaN"), json!("1e-100"), json!(false)] {
        assert_eq!(number(&bad), None);
    }
}

#[test]
fn overview_combines_equity_without_double_counting_wallets() {
    let (mut data, market) = fixture();
    data["spot"]["balances"] = json!([
        {"asset":"USDT", "free":"10", "locked":"0"},
        {"asset":"BTC", "free":"1.5", "locked":"0.5"},
        {"asset":"LDUSDC", "free":"99", "locked":"0"}
    ]);
    data["earn"] = json!([{"asset":"USDT", "totalAmount":"50"}]);
    data["locked"] = json!([{"asset":"USDT", "amount":"25"}]);
    data["funding"] =
        json!([{"asset":"USDT", "free":"1", "locked":"2", "freeze":"3", "withdrawing":"4"}]);
    data["usds"]["assets"] = json!([{"asset":"USDT", "marginBalance":"20"}]);
    data["coin"]["assets"] = json!([{"asset":"BTC", "marginBalance":"1", "walletBalance":"0.5"}]);
    data["wallets"] = json!([
        {"walletName":"Trading Bots", "balance":"55"}, {"walletName":"Spot", "balance":"230"}
    ]);
    let p = calculate(&data, &market);

    assert!(p.warnings.is_empty());
    assert_eq!(p.overview.rows[0].name, "BTC");
    assert_eq!(p.overview.rows[0].quantity, Some(3.into()));
    assert_eq!(p.overview.rows[0].share, Some(66.into()));
    assert_eq!(p.overview.summary.value, Some(500.into()));
    assert_eq!(p.spot.rows.len(), 2);
    assert_eq!(p.spot.rows[0].value, Some(220.into()));
    assert_eq!(p.spot.summary.day, Some(20.into()));
    assert_eq!(p.contract.rows[0].name, "BTC 抵押");
    assert_eq!(p.contract.summary.day, Some(5.into()));
    assert_eq!(p.overview.summary.day, Some(25.into()));
}

#[test]
fn long_short_inverse_and_funding_use_their_own_units() {
    let (mut data, mut market) = fixture();
    data["positions"] = json!([{
        "symbol":"BTCUSDT", "positionSide":"SHORT", "positionAmt":"2",
        "notional":"-220", "entryPrice":"90", "markPrice":"110", "marginAsset":"USDT",
        "unRealizedProfit":"-40", "positionInitialMargin":"8", "initialMargin":"999"
    }]);
    data["coin_positions"] = json!([{
        "symbol":"DOGEUSD_PERP", "positionSide":"LONG", "positionAmt":"2",
        "entryPrice":"0.08", "markPrice":"0.1", "unRealizedProfit":"50"
    }]);
    data["coin"]["positions"] = json!([
        {"symbol":"DOGEUSD_PERP", "positionSide":"SHORT", "positionInitialMargin":"10"},
        {"symbol":"DOGEUSD_PERP", "positionSide":"LONG", "positionInitialMargin":"20"}
    ]);
    data["u_fees"] = json!([{"asset":"USDT","income":"0.5"}]);
    data["c_fees"] = json!([{"asset":"DOGE","income":"-1"}]);
    market["coin_info"] = json!({"symbols":[
        {"symbol":"DOGEUSD_PERP","marginAsset":"DOGE","contractSize":"10"}
    ]});
    market["futures-coin:DOGEUSD_PERP"] = json!([[0, "0.08"]]);
    market["futures-usds:BTCUSDT"] = json!([[0, "100"]]);
    let p = calculate(&data, &market);

    assert!(p.warnings.is_empty());
    assert_eq!(p.contract.rows[0].name, "BTC 空");
    assert_eq!(p.contract.rows[0].day, Some((-20).into()));
    assert_eq!(p.contract.rows[1].name, "DOGEUSD 多");
    assert_eq!(p.contract.rows[1].quantity_unit, "张");
    assert_eq!(p.contract.rows[1].day, Some(5.into()));
    assert_eq!(p.contract.rows[1].roi, Some(250.into()));
    assert_eq!(p.contract.summary.margin, Some(10.into()));
    assert_eq!(p.contract.summary.roi, Some((-350).into()));
    assert_eq!(p.contract.summary.notional, Some(240.into()));
    assert_eq!(p.contract.summary.day, Some(Decimal::new(-146, 1)));

    market["coin_info"] = Value::Null;
    let incomplete = calculate(&data, &market);
    assert_eq!(incomplete.contract.summary.day, None);
    assert_eq!(incomplete.contract.summary.notional, None);
    assert_eq!(incomplete.contract.rows[0].day, Some((-20).into()));
}

#[test]
fn coin_wallet_failure_only_hides_contract_day() {
    let (mut data, mut market) = fixture();
    data["coin"] = Value::Null;
    data["positions"] = json!([{
        "symbol":"BTCUSDT", "positionSide":"SHORT", "positionAmt":"2",
        "notional":"-220", "entryPrice":"90", "markPrice":"110", "marginAsset":"USDT",
        "unRealizedProfit":"-40", "positionInitialMargin":"8"
    }]);
    market["futures-usds:BTCUSDT"] = json!([[0, "100"]]);
    let contract = calculate(&data, &market).contract;

    assert_eq!(contract.summary.notional, Some(220.into()));
    assert_eq!(contract.summary.margin, Some(8.into()));
    assert_eq!(contract.summary.pnl, Some((-40).into()));
    assert_eq!(contract.summary.roi, Some((-500).into()));
    assert_eq!(contract.summary.day, None);
    assert_eq!(contract.rows.last().unwrap().name, "币本位钱包未取得");
}

#[test]
fn missing_values_never_turn_into_zero_balances() {
    let (mut data, market) = fixture();
    let empty = calculate(&data, &market);
    assert_eq!(empty.overview.summary.value, Some(Decimal::ZERO));
    assert_eq!(empty.overview.summary.share, None);
    assert_eq!(empty.btc.change, Some(10.into()));

    data["positions"] = Value::Null;
    data["wallets"] = json!([
        {"walletName":"Trading Bots", "balance":"0"}, {"walletName":"Margin", "balance":"1"}
    ]);
    let partial = calculate(&data, &market);
    assert_eq!(partial.overview.summary.value, None);
    assert_eq!(partial.spot.summary.day, Some(Decimal::ZERO));
    assert_eq!(partial.contract.summary.day, None);
    assert_eq!(partial.contract.summary.notional, None);
    assert_eq!(partial.overview.summary.day, None);
    assert_eq!(
        partial.warnings,
        ["总资产未完整取得", "合约今日盈亏未完整取得"]
    );

    let failed = calculate(&Value::Null, &Value::Null);
    assert_eq!(failed.warnings.len(), 4);
    assert_eq!(failed.spot.summary.value, None);
    assert_eq!(failed.spot.rows[0].name, "现货未取得");
}

#[test]
fn currency_overflow_is_incomplete() {
    let (mut data, market) = fixture();
    data["spot"]["balances"] =
        json!([{"asset":"BTC", "free":Decimal::MAX.to_string(), "locked":"0"}]);
    let p = calculate(&data, &market);
    assert_eq!(p.spot.summary.value, None);
    assert_eq!(p.overview.summary.value, None);
    assert_eq!(p.spot.summary.day, None);
}
