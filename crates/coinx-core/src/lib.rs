use rust_decimal::Decimal;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BTreeMap;

pub const IGNORED: &[&str] = &["LDUSDC", "EFI", "PARA", "BTTC"];

#[derive(Clone, Debug, Default)]
pub struct Portfolio {
    pub overview: Group,
    pub spot: Group,
    pub contract: Group,
    pub btc: Row,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Group {
    pub rows: Vec<Row>,
    pub summary: Row,
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub name: String,
    pub quantity_unit: String,
    pub quantity: Option<Decimal>,
    pub price: Option<Decimal>,
    pub entry: Option<Decimal>,
    pub mark: Option<Decimal>,
    pub value: Option<Decimal>,
    pub change: Option<Decimal>,
    pub day: Option<Decimal>,
    pub share: Option<Decimal>,
    pub notional: Option<Decimal>,
    pub margin: Option<Decimal>,
    pub pnl: Option<Decimal>,
    pub roi: Option<Decimal>,
}

pub fn number(value: &Value) -> Option<Decimal> {
    let text = match value {
        Value::String(text) => text.trim(),
        Value::Number(n) => n.as_str(),
        _ => return None,
    };
    if text.contains(['e', 'E']) {
        Decimal::from_scientific(text).ok()
    } else {
        Decimal::from_str_exact(text).ok()
    }
}

fn total(values: impl IntoIterator<Item = Option<Decimal>>) -> Option<Decimal> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, |sum, value| sum.checked_add(value?))
}

fn product(left: Option<Decimal>, right: Option<Decimal>) -> Option<Decimal> {
    left?.checked_mul(right?)
}

fn difference(left: Option<Decimal>, right: Option<Decimal>) -> Option<Decimal> {
    left?.checked_sub(right?)
}

fn percent(value: Option<Decimal>, base: Option<Decimal>) -> Option<Decimal> {
    let base = base.filter(|n| *n > Decimal::ZERO)?;
    value?.checked_div(base)?.checked_mul(Decimal::ONE_HUNDRED)
}

fn asset_row(asset: &str, quantity: Option<Decimal>, market: &Value) -> Row {
    let price = number(&market[asset]["lastPrice"]);
    let opening = number(&market[asset]["openPrice"]);
    let movement = difference(price, opening);
    Row {
        name: asset.to_owned(),
        quantity,
        price,
        value: product(quantity, price),
        change: percent(movement, opening),
        day: product(quantity, movement),
        ..Row::default()
    }
}

fn balances(data: &Value, market: &Value) -> (Group, Group) {
    let mut spot = Vec::new();
    let mut overview = Vec::new();
    let mut quantities = BTreeMap::new();

    let sources: [(&str, &str, &[&str]); 6] = [
        ("spot", "现货", &["free", "locked"]),
        ("earn", "Simple Earn 活期", &["totalAmount"]),
        ("locked", "Simple Earn 定期", &["amount"]),
        (
            "funding",
            "资金账户",
            &["free", "locked", "freeze", "withdrawing"],
        ),
        ("usds", "U 本位账户权益", &["marginBalance"]),
        ("coin", "币本位账户权益", &["marginBalance"]),
    ];
    for (key, label, fields) in sources {
        let account = match key {
            "spot" => &data[key]["balances"],
            "usds" | "coin" => &data[key]["assets"],
            _ => &data[key],
        };
        let Some(rows) = account.as_array() else {
            let missing = Row {
                name: format!("{label}未取得"),
                ..Row::default()
            };
            if key == "spot" {
                spot.push(missing.clone());
            }
            overview.push(missing);
            continue;
        };

        for row in rows {
            let asset = row["asset"].as_str().unwrap_or_default();
            if IGNORED.contains(&asset) {
                continue;
            }
            let quantity = total(fields.iter().map(|field| number(&row[*field])));
            if key == "spot" {
                spot.push(asset_row(asset, quantity, market));
            }
            let sum = quantities.entry(asset).or_insert(Some(Decimal::ZERO));
            *sum = total([*sum, quantity]);
        }
    }

    for (asset, quantity) in quantities {
        if quantity != Some(Decimal::ZERO) {
            overview.push(asset_row(asset, quantity, market));
        }
    }
    append_wallets(&mut overview, &data["wallets"]);
    overview.sort_by_key(|row| Reverse(row.value.unwrap_or_default()));
    let whole = total(overview.iter().map(|row| row.value));
    for row in &mut overview {
        row.share = percent(row.value, whole);
    }
    let overview = Group {
        rows: overview,
        summary: Row {
            name: "总资产".into(),
            value: whole,
            share: percent(whole, whole),
            ..Row::default()
        },
    };

    spot.sort_by_key(|row| Reverse(row.value.unwrap_or_default()));
    let value = total(spot.iter().map(|row| row.value));
    let day = total(spot.iter().map(|row| row.day));
    let spot = Group {
        rows: spot,
        summary: Row {
            name: "合计".into(),
            value,
            day,
            change: percent(day, difference(value, day)),
            ..Row::default()
        },
    };
    (overview, spot)
}

fn append_wallets(rows: &mut Vec<Row>, wallets: &Value) {
    let wallets = wallets.as_array().map(Vec::as_slice).unwrap_or_default();
    let bots = wallets
        .iter()
        .find(|w| w["walletName"] == "Trading Bots")
        .and_then(|w| number(&w["balance"]));
    if bots != Some(Decimal::ZERO) {
        rows.push(Row {
            name: "交易机器人".into(),
            value: bots,
            ..Row::default()
        });
    }
    for wallet in wallets {
        let name = wallet["walletName"].as_str().unwrap_or("未知");
        if !matches!(
            name,
            "Spot" | "Funding" | "Earn" | "USDⓈ-M Futures" | "COIN-M Futures" | "Trading Bots"
        ) && number(&wallet["balance"]) != Some(Decimal::ZERO)
        {
            rows.push(Row {
                name: format!("其他账户待核实：{name}"),
                ..Row::default()
            });
        }
    }
}

fn side(position: &Value) -> &str {
    position["positionSide"].as_str().unwrap_or("BOTH")
}

fn position_row(position: &Value, market: &Value, coin: bool, account: &Value) -> Row {
    let symbol = position["symbol"].as_str().unwrap_or_default();
    // 币本位的仓位初始保证金可能只出现在账户响应中，双向持仓须按方向匹配。
    let details = if coin {
        account["positions"].as_array().and_then(|rows| {
            rows.iter()
                .find(|p| p["symbol"] == symbol && side(p) == side(position))
        })
    } else {
        None
    };
    let field = |key: &str| position.get(key).or_else(|| details?.get(key));
    let group = if coin { "futures-coin" } else { "futures-usds" };
    let opening = number(&market[format!("{group}:{symbol}")][0][1]);
    let quantity = number(&position["positionAmt"]).map(|n| match side(position) {
        "SHORT" => -n.abs(),
        "LONG" => n.abs(),
        _ => n,
    });

    let mut entry = field("entryPrice").and_then(number);
    let mut mark = field("markPrice").and_then(number);
    let movement = difference(mark, opening);
    let metadata = if coin {
        market["coin_info"]["symbols"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["symbol"] == symbol))
    } else {
        Some(position)
    };
    let conversion = metadata
        .and_then(|info| info["marginAsset"].as_str())
        .and_then(|asset| number(&market[asset]["lastPrice"]));

    let (notional, day) = if coin {
        let face = metadata.and_then(|info| number(&info["contractSize"]));
        let signed_value = product(quantity, face);
        let inverse_move = difference(
            opening.and_then(|p| Decimal::ONE.checked_div(p)),
            mark.and_then(|p| Decimal::ONE.checked_div(p)),
        );
        (
            signed_value.map(|n| n.abs()),
            product(product(signed_value, inverse_move), conversion),
        )
    } else {
        let notional = number(&position["notional"])
            .map(|n| n.abs())
            .or_else(|| product(quantity.map(|n| n.abs()), mark));
        entry = product(entry, conversion);
        mark = product(mark, conversion);
        (
            product(notional, conversion),
            product(product(quantity, movement), conversion),
        )
    };

    let margin = field("positionInitialMargin").and_then(number);
    let pnl = field("unRealizedProfit")
        .or_else(|| field("unrealizedProfit"))
        .and_then(number);
    let ticker = symbol.strip_suffix("USDT").unwrap_or(symbol);
    let ticker = ticker.strip_suffix("_PERP").unwrap_or(ticker);
    let direction = if quantity.is_some_and(|n| n < Decimal::ZERO) {
        "空"
    } else {
        "多"
    };

    Row {
        name: format!("{ticker} {direction}"),
        quantity_unit: if coin { "张".into() } else { String::new() },
        quantity: quantity.map(|n| n.abs()),
        entry: entry.filter(|n| *n > Decimal::ZERO),
        mark,
        notional,
        pnl: product(pnl, conversion),
        margin: product(margin, conversion),
        roi: percent(pnl, margin),
        change: percent(movement, opening),
        day,
        ..Row::default()
    }
}

fn funding_fee(fees: &Value, market: &Value) -> Option<Decimal> {
    total(fees.as_array()?.iter().map(|fee| {
        let asset = fee["asset"].as_str()?;
        product(number(&fee["income"]), number(&market[asset]["lastPrice"]))
    }))
}

fn contracts(data: &Value, market: &Value) -> Group {
    let mut rows = Vec::new();
    for (key, label, coin) in [
        ("positions", "U 本位持仓", false),
        ("coin_positions", "币本位持仓", true),
    ] {
        if let Some(positions) = data[key].as_array() {
            rows.extend(
                positions
                    .iter()
                    .map(|p| position_row(p, market, coin, &data["coin"])),
            );
        } else {
            rows.push(Row {
                name: format!("{label}未取得"),
                ..Row::default()
            });
        }
    }
    rows.sort_by_key(|row| Reverse(row.notional.unwrap_or_default()));

    let mut summary = Row {
        name: "合计".into(),
        ..Row::default()
    };
    summary.notional = total(rows.iter().map(|r| r.notional));
    summary.margin = total(rows.iter().map(|r| r.margin));
    summary.pnl = total(rows.iter().map(|r| r.pnl));
    summary.roi = percent(summary.pnl, summary.margin);

    let Some(collateral) = data["coin"]["assets"].as_array() else {
        rows.push(Row {
            name: "币本位钱包未取得".into(),
            ..Row::default()
        });
        return Group { rows, summary };
    };

    for holding in collateral {
        let asset = holding["asset"].as_str().unwrap_or_default();
        let balance = number(&holding["walletBalance"]);
        if !IGNORED.contains(&asset) && balance != Some(Decimal::ZERO) {
            let mut row = asset_row(asset, balance, market);
            row.name.push_str(" 抵押");
            rows.push(row);
        }
    }
    summary.day = total([
        total(rows.iter().map(|row| row.day)),
        funding_fee(&data["u_fees"], market),
        funding_fee(&data["c_fees"], market),
    ]);
    Group { rows, summary }
}

pub fn calculate(data: &Value, market: &Value) -> Portfolio {
    let (mut overview, spot) = balances(data, market);
    let contract = contracts(data, market);
    overview.summary.day = total([spot.summary.day, contract.summary.day]);
    let btc = asset_row("BTC", Some(Decimal::ZERO), market);

    let mut warnings = Vec::new();
    for (label, amount) in [
        ("总资产", overview.summary.value),
        ("现货今日盈亏", spot.summary.day),
        ("合约今日盈亏", contract.summary.day),
        ("BTC 价格", btc.price),
    ] {
        if amount.is_none() {
            warnings.push(format!("{label}未完整取得"));
        }
    }
    Portfolio {
        overview,
        spot,
        contract,
        btc,
        warnings,
    }
}
