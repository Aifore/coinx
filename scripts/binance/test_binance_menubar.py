import unittest
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from types import SimpleNamespace
from unittest.mock import patch

try:
    import binance_menubar as bar
except ModuleNotFoundError as error:
    if error.name not in {"objc", "rumps", "AppKit"}:
        raise
    raise unittest.SkipTest("菜单测试需 macOS 及 rumps") from error


class MenuTest(unittest.TestCase):
    def test_menu_starts_with_total_assets(self):
        summary = dict(name="总资产", value=Decimal("12345.67"), day=None)
        groups = (("总览", [], summary, bar.OVERVIEW_COLUMNS, "value"),)
        report = bar.Snapshot(datetime.now(UTC), groups, {}, [])
        self.assertEqual(report.detail_items()[0].title, "总资产  12,346 USDT")
        summary["value"] = None
        self.assertEqual(report.detail_items()[0].title, "总资产  未取得")

    def test_incomplete_pnl_is_not_displayed_as_full_or_zero(self):
        self.assertEqual(bar.headline(None, None), "₿ 未取得 ⚠")
        self.assertEqual(bar.headline(Decimal("1.6"), None), "₿ 仅现货 2 ⚠")
        self.assertEqual(bar.headline(None, Decimal("-1.2")), "₿ 仅合约 -1 ⚠")

    def test_headline_rounds_only_displayed_amounts(self):
        self.assertEqual(bar.headline(Decimal("999.4"), Decimal("0.4")), "₿ 1,000")
        btc = dict(price=Decimal("47654.8"), change=Decimal("1.2"))
        self.assertEqual(bar.btc_headline(btc), "₿ 47,655 +1.2%")

    def test_partial_snapshot_keeps_history_separate(self):
        now = datetime.now(UTC)
        previous = bar.Snapshot(
            now - timedelta(minutes=2), (), {"pnl": "old", "btc": "old"}, []
        )
        current = bar.Snapshot(now, (), {"pnl": "new", "btc": "new"}, ["查询失败"])
        app = SimpleNamespace(last_complete=previous, update_title=lambda: None)
        with patch.object(bar.Snapshot, "detail_items", return_value=[]):
            items = bar.PnlApp.report_items(app, current)
            self.assertTrue(items[-1].title.startswith("上次完整数据"))
            self.assertEqual(app.titles["pnl"], "new ⚠")
            self.assertEqual(current.titles["pnl"], "new")
            previous.updated_at = now - timedelta(days=1)
            bar.PnlApp.report_items(app, previous, stale=True)
            self.assertNotIn("old", app.titles["pnl"])
            self.assertTrue(app.titles["btc"].endswith("⚠"))

    def test_failed_refresh_releases_time_budget(self):
        client = bar.Binance("unused")
        data = dict(spot=None, positions=None, usds=None)
        with patch.object(bar, "collect", return_value=(data, {})):
            with self.assertRaises(bar.QueryError):
                bar.fetch_snapshot(client)
        self.assertIsNone(client.deadline)
