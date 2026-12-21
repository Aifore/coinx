#![cfg(unix)]

use coinx_binance::Client;
use coinx_core::calculate;
use std::path::Path;

#[test]
fn desktop_matches_python_report_for_mixed_accounts() {
    let cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/binance-cli");
    let (data, market, warnings) = Client::new(cli).collect(1_735_732_800_000);
    assert!(warnings.is_empty(), "{warnings:?}");

    let portfolio = calculate(&data, &market);
    assert!(portfolio.warnings.is_empty(), "{:?}", portfolio.warnings);

    // 同一份 CLI 回放在 Python collect(menubar=True) 下的结果，固定在 2025-01-01 12:00 UTC。
    assert_eq!(portfolio.overview.summary.value, Some(2295.into()));
    assert_eq!(portfolio.overview.rows.len(), 4);
    assert_eq!(portfolio.btc.price, Some(125_000.into()));
    assert_eq!(portfolio.spot.summary.value, Some(460.into()));
    assert_eq!(portfolio.spot.summary.day, Some(60.into()));
    assert_eq!(portfolio.spot.summary.change, Some(15.into()));

    let contract = portfolio.contract.summary;
    assert_eq!(contract.notional, Some(1420.into()));
    assert_eq!(contract.margin, Some(225.into()));
    assert_eq!(contract.pnl, Some(270.into()));
    assert_eq!(contract.roi, Some(120.into()));
    assert_eq!(contract.day, Some("481.1".parse().unwrap()));
}
