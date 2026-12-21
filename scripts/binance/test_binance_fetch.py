import json
import subprocess
import unittest
from datetime import UTC, datetime, timedelta
from unittest.mock import patch

from binance_report import Binance, InvalidSymbol, QueryError, collect


def response(data=None, error=""):
    return subprocess.CompletedProcess([], int(bool(error)), json.dumps(data), error)


class RequestTest(unittest.TestCase):
    def setUp(self):
        self.client = Binance("cli")

    @patch("binance_report.time.sleep")
    @patch("binance_report.subprocess.run")
    def test_transport_errors_retry_without_leaking_signed_url(self, run, sleep):
        error = "HTTP request failed: error sending request for url (https://example/?signature=secret)"
        run.side_effect = [response(error=error), response([])]
        self.assertEqual(self.client.call("wallet", "funding-wallet"), [])
        self.assertEqual(run.call_count, 2)
        run.side_effect = [response(error=error)] * 3
        with self.assertRaisesRegex(ValueError, "网络") as raised:
            self.client.call("wallet", "funding-wallet")
        self.assertNotIn("secret", str(raised.exception))
        self.assertEqual(run.call_count, 5)

    @patch("binance_report.time.sleep")
    @patch("binance_report.subprocess.run")
    def test_transient_failures_and_deadline(self, run, sleep):
        run.side_effect = [
            subprocess.TimeoutExpired(["cli"], 8),
            response({"code": -1021}),
            response([]),
        ]
        self.assertEqual(self.client.call("wallet", "funding-wallet"), [])
        self.client.deadline = 0
        with self.assertRaisesRegex(ValueError, "刷新超时"):
            self.client.call("wallet", "funding-wallet")
        self.assertEqual(run.call_count, 3)

    @patch("binance_report.subprocess.run")
    def test_permanent_errors_and_rate_limits_do_not_retry(self, run):
        for result in (
            response(error="Invalid API-key, IP, or permissions ?signature=502"),
            response(error="HTTP 429 Too many requests"),
            response({"code": -1003}),
            response({"code": -2015}),
        ):
            run.reset_mock()
            run.return_value = result
            with self.assertRaises(ValueError):
                self.client.call("wallet", "funding-wallet")
            run.assert_called_once()

    @patch("binance_report.subprocess.run")
    def test_batch_cli_flags(self, run):
        run.return_value = response([])
        self.client.call(
            "spot",
            "ticker-trading-day",
            symbols=["BTCUSDT", "ETHUSDT"],
            time_zone="0:00",
        )
        self.assertEqual(
            run.call_args.args[0],
            [
                "cli",
                "spot",
                "ticker-trading-day",
                "--symbols",
                "BTCUSDT",
                "--symbols",
                "ETHUSDT",
                "--time-zone",
                "0:00",
            ],
        )


class CollectTest(unittest.TestCase):
    def setUp(self):
        self.client = Binance("cli")
        self.now = datetime(2026, 12, 19, tzinfo=UTC)
        self.batches = []
        self.single = []
        self.candles = []
        self.commands = []
        self.partial = False
        self.invalid = False
        self.batch_error = None

    def call(self, group, command, **params):
        self.commands.append(command)
        day = int(self.now.timestamp() * 1000)
        if command == "get-account":
            return {"balances": [{"asset": "ETH", "free": "1", "locked": "0"}]}
        if command == "position-information-v3":
            return [{"symbol": "ETHUSDT", "positionAmt": "1"}]
        if command == "mark-price-kline-candlestick-data":
            self.candles.append(params["start_time"])
            return [[day, "0" if self.invalid else "12"]]
        if command == "ticker-trading-day":

            def ticker(symbol):
                return dict(symbol=symbol, openTime=day, openPrice="12", lastPrice="15")

            if "symbols" in params:
                self.batches.append(params["symbols"])
                if self.batch_error:
                    raise self.batch_error
                return (
                    [ticker("BTCUSDT")]
                    if self.partial
                    else [ticker(s) for s in reversed(params["symbols"])]
                )
            self.single.append(params["symbol"])
            return ticker(params["symbol"])
        if command.startswith("account-information"):
            return {"assets": []}
        return []

    def fetch(self, bar=True):
        warnings = []
        with (
            patch.object(self.client, "call", side_effect=self.call),
            patch.object(self.client, "paged", return_value=[]),
        ):
            _, market = collect(self.client, self.now, warnings, menubar=bar)
        return market, warnings

    def test_only_valid_same_day_opening_is_reused(self):
        self.invalid = True
        market, warnings = self.fetch()
        self.assertIsNone(market["futures-usds:ETHUSDT"])
        self.assertTrue(warnings)
        self.invalid = False
        for _ in range(2):
            market, warnings = self.fetch()
            self.assertFalse(warnings)
            self.assertEqual(market["ETH"]["symbol"], "ETHUSDT")
        self.assertEqual(len(self.candles), 2)
        self.assertEqual(len(self.batches), 3)
        self.assertEqual(self.commands.count("get-account"), 3)
        self.assertNotIn("get-open-orders", self.commands)
        self.now += timedelta(days=1)
        self.fetch()
        self.assertEqual(len(self.candles), 3)
        self.assertNotEqual(self.candles[0], self.candles[-1])
        self.fetch(bar=False)
        self.assertIn("get-open-orders", self.commands)

    def test_batch_only_requeries_missing_symbols(self):
        self.partial = True
        market, warnings = self.fetch()
        self.assertEqual(self.single, ["ETHUSDT"])
        self.assertFalse(warnings)
        self.assertEqual(market["BTC"]["symbol"], "BTCUSDT")

    def test_bad_symbol_falls_back_but_rate_limit_does_not_fan_out(self):
        self.batch_error = InvalidSymbol("无效交易对")
        market, warnings = self.fetch()
        self.assertFalse(warnings)
        self.assertCountEqual(self.single, ["BTCUSDT", "ETHUSDT"])
        self.assertEqual(market["ETH"]["symbol"], "ETHUSDT")

        self.batch_error = QueryError("请求受限")
        self.single.clear()
        market, warnings = self.fetch()
        self.assertTrue(warnings)
        self.assertEqual(self.single, [])
        self.assertIsNone(market["BTC"])
        self.assertIsNone(market["ETH"])

    def test_malformed_accounts_are_isolated(self):
        def malformed(group, command, **params):
            if command == "get-account":
                return {}
            if command == "position-information-v3":
                return [{"symbol": "ETHUSDT"}]
            return self.call(group, command, **params)

        warnings = []
        with (
            patch.object(self.client, "call", side_effect=malformed),
            patch.object(self.client, "paged", return_value=[]),
        ):
            data, market = collect(self.client, self.now, warnings, menubar=True)
        self.assertIsNone(data["positions"])
        self.assertIsNone(data["spot"])
        self.assertEqual(market["BTC"]["symbol"], "BTCUSDT")
        self.assertEqual(len(warnings), 2)
