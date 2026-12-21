# /// script
# requires-python = ">=3.11"
# dependencies = ["rumps"]
# ///
import fcntl
import logging
import os
import shutil
import signal
import tempfile
import threading
import time
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path

import objc
import rumps
from AppKit import (
    NSEvent,
    NSEventMaskLeftMouseUp,
    NSEventMaskRightMouseUp,
    NSEventModifierFlagOption,
    NSBox,
    NSBoxSeparator,
    NSColor,
    NSControlSizeRegular,
    NSFont,
    NSFontAttributeName,
    NSFontWeightRegular,
    NSFontWeightSemibold,
    NSForegroundColorAttributeName,
    NSMutableParagraphStyle,
    NSParagraphStyleAttributeName,
    NSScroller,
    NSScrollerStyleLegacy,
    NSScrollView,
    NSTextAlignmentRight,
    NSTextField,
    NSTextTab,
    NSView,
)
from Foundation import (
    NSObject,
    NSAttributedString,
    NSMakeRect,
    NSMaxX,
    NSMutableAttributedString,
    NSUserDefaults,
)
from PyObjCTools.AppHelper import callAfter

from binance_report import (
    ZERO,
    Binance,
    QueryError,
    collect,
    contract_summary,
    core_data_missing,
    daily_breakdown,
    overview,
    fmt,
    spot_row,
    spot_summary,
    total,
)

REFRESH_MINUTES_OPTIONS = (1, 2, 5, 15, 30, 60)
DEFAULT_REFRESH_MINUTES = 5
REFRESH_TIMEOUT = 45
REFRESH_MINUTES_KEY = "binancePnlRefreshMinutes"
TITLE_MODES = dict(pnl="今日盈亏", btc="BTC 价格")
TITLE_MODE_KEY = "binancePnlTitleMode"
COLUMN_GAP = 12
ROW_INSET = 12
ROW_PADDING = 4
LINE_HEIGHT = 19
DIVIDER_SPACE = 7
WHEEL_LINE_STEP = 12
# 数据列可见宽度上限，超出部分左右滑动；屏幕右侧仍放不下时调小此值
MAX_SCROLL_WIDTH = 360
LOCK_PATH = Path(tempfile.gettempdir()) / "binance-menubar.lock"
TAKEOVER_TIMEOUT = 5
FONT = NSFont.monospacedDigitSystemFontOfSize_weight_(12, NSFontWeightRegular)
BOLD_FONT = NSFont.monospacedDigitSystemFontOfSize_weight_(12, NSFontWeightSemibold)

SPOT_COLUMNS = (
    ("币种", "name", "text"),
    ("数量", "quantity", "number"),
    ("现价", "price", "number"),
    ("市值", "value", "money"),
    ("涨幅", "change", "percent"),
    ("今日", "day", "pnl"),
)
OVERVIEW_COLUMNS = (
    ("币种", "name", "text"),
    ("数量", "quantity", "number"),
    ("现价", "price", "number"),
    ("市值", "value", "money"),
    ("占比", "share", "share"),
)
CONTRACT_COLUMNS = (
    ("合约", "name", "text"),
    ("数量", "quantity", "number"),
    ("开仓价", "entry", "number"),
    ("现价", "mark", "number"),
    ("仓位", "notional", "money"),
    ("保证金", "margin", "money"),
    ("浮盈", "pnl", "pnl"),
    ("回报率", "roi", "percent"),
    ("今日", "day", "pnl"),
)


def number(value):
    if value is None:
        return "未取得"
    if abs(value) >= 1000:
        return f"{value:,.0f}"
    if abs(value) >= 1 or value == 0:
        return f"{value:,.2f}"
    significant_decimals = 3 - value.adjusted()
    return f"{value:.{significant_decimals}f}"


FORMATTERS = dict(
    text=str,
    number=number,
    money=number,
    pnl=lambda value: fmt(value, signed=True),
    percent=lambda value: "—" if value is None else f"{value:+.1f}%",
    share=lambda value: "—" if value is None else f"{value:.1f}%",
)


def sign_color(value):
    if value is None:
        return NSColor.secondaryLabelColor()
    if value > 0:
        return NSColor.systemGreenColor()
    if value < 0:
        return NSColor.systemRedColor()
    return NSColor.labelColor()


def cells(row, columns):
    result = []
    for _, key, kind in columns:
        if key not in row:
            result.append(("—", NSColor.tertiaryLabelColor()))
            continue
        value = row[key]
        signed = kind in {"pnl", "percent"}
        color = sign_color(value) if signed else NSColor.labelColor()
        unit = row.get(f"{key}_unit", "") if value is not None else ""
        result.append((f"{FORMATTERS[kind](value)}{unit}", color))
    return result


def text_width(text, font=FONT):
    attributes = {NSFontAttributeName: font}
    return (
        NSAttributedString.alloc()
        .initWithString_attributes_(text, attributes)
        .size()
        .width
    )


def tab_stops(widths, start=0):
    # 菜单里没有表格控件：按实测文字宽度设置右对齐制表位，中英文混排也能对齐
    stops, location = [], start
    for width in widths:
        location += width
        stops.append(
            NSTextTab.alloc().initWithTextAlignment_location_options_(
                NSTextAlignmentRight, location, {}
            )
        )
        location += COLUMN_GAP
    return stops


def paragraph_style(stops):
    style = NSMutableParagraphStyle.alloc().init()
    style.setTabStops_(stops)
    # 固定行高：冻结列和滚动列分属两个文本框，中文回退字体行高不同会导致行错位
    style.setMinimumLineHeight_(LINE_HEIGHT)
    style.setMaximumLineHeight_(LINE_HEIGHT)
    return style


def attributed(lines, style, tabbed, divider_after=None):
    """lines 为 [(字体, [(文字, 颜色), ...])]；tabbed 时每格前加制表符跳到右对齐列。"""
    divider_style = style.mutableCopy()
    divider_style.setParagraphSpacing_(DIVIDER_SPACE)
    result = NSMutableAttributedString.alloc().init()
    for index, (font, line_cells) in enumerate(lines):
        for text, color in line_cells:
            attributes = {
                NSFontAttributeName: font,
                NSForegroundColorAttributeName: color,
                NSParagraphStyleAttributeName: (
                    divider_style if index == divider_after else style
                ),
            }
            prefix = "\t" if tabbed else ""
            result.appendAttributedString_(
                NSAttributedString.alloc().initWithString_attributes_(
                    f"{prefix}{text}", attributes
                )
            )
        if index < len(lines) - 1:
            result.appendAttributedString_(
                NSAttributedString.alloc().initWithString_("\n")
            )
    return result


def fitted_label(text):
    label = NSTextField.labelWithAttributedString_(text)
    label.sizeToFit()
    return label


class TopAlignedView(NSView):
    # 翻转坐标后，滚动区比数据高时数据贴顶，与左侧冻结列逐行对齐
    def isFlipped(self):
        return True


class HorizontalScrollView(NSScrollView):
    # 鼠标滚轮只有纵向位移，表格只能横向滚动，换算成横向才能用滚轮翻看右侧列
    def scrollWheel_(self, event):
        delta_x, delta_y = event.scrollingDeltaX(), event.scrollingDeltaY()
        if abs(delta_y) <= abs(delta_x):
            return objc.super(HorizontalScrollView, self).scrollWheel_(event)
        step = 1 if event.hasPreciseScrollingDeltas() else WHEEL_LINE_STEP
        clip = self.contentView()
        bounds = clip.bounds()
        moved = ((bounds.origin.x - delta_y * step, bounds.origin.y), bounds.size)
        clip.scrollToPoint_(clip.constrainBoundsRect_(moved).origin)
        self.reflectScrolledClipView_(clip)


def table_view(lines, divider_after):
    """首列冻结在左侧，其余列放进可横向滚动的区域。"""
    names = fitted_label(
        attributed(
            [(font, row[:1]) for font, row in lines],
            paragraph_style([]),
            False,
            divider_after,
        )
    )
    values = [(font, row[1:]) for font, row in lines]
    widths = [
        max(text_width(text, font) for font, (text, _) in column)
        for column in zip(*([(font, cell) for cell in row] for font, row in values))
    ]
    data = fitted_label(
        attributed(values, paragraph_style(tab_stops(widths)), True, divider_after)
    )

    content = data.frame().size
    scrollable = content.width > MAX_SCROLL_WIDTH
    # 按常驻滚动条的高度在底部留位：接鼠标时系统用常驻样式，会占用高度挤压数据；
    # 触控板的悬浮样式则正好落在这段空白上，不会盖住最后一行
    scroller_space = (
        NSScroller.scrollerWidthForControlSize_scrollerStyle_(
            NSControlSizeRegular, NSScrollerStyleLegacy
        )
        if scrollable
        else 0
    )
    scroll_height = content.height + scroller_space
    scroll = HorizontalScrollView.alloc().initWithFrame_(
        NSMakeRect(
            ROW_INSET + names.frame().size.width + COLUMN_GAP,
            ROW_PADDING,
            min(content.width, MAX_SCROLL_WIDTH),
            scroll_height,
        )
    )
    scroll.setDrawsBackground_(False)
    scroll.setHasHorizontalScroller_(scrollable)
    document = TopAlignedView.alloc().initWithFrame_(
        NSMakeRect(0, 0, content.width, content.height)
    )
    data.setFrameOrigin_((0, 0))
    document.addSubview_(data)
    scroll.setDocumentView_(document)

    height = scroll_height + ROW_PADDING * 2
    names.setFrameOrigin_((ROW_INSET, height - ROW_PADDING - names.frame().size.height))
    width = NSMaxX(scroll.frame()) + ROW_INSET
    # 让分隔线落在“合计行基线”与“下一行大写字母顶部”正中：
    # 固定行高多出的行距在文字上方，数字又没有下伸部分，按行框居中会偏上
    leading_above = LINE_HEIGHT - (FONT.ascender() - FONT.descender())
    space_below = leading_above + FONT.ascender() - FONT.capHeight()
    space_above = -FONT.descender()
    divider_y = (
        height
        - ROW_PADDING
        - LINE_HEIGHT * (divider_after + 1)
        - DIVIDER_SPACE / 2
        - (space_below - space_above) / 2
    )
    divider = NSBox.alloc().initWithFrame_(
        NSMakeRect(ROW_INSET, divider_y, width - ROW_INSET * 2, 1)
    )
    divider.setBoxType_(NSBoxSeparator)
    view = NSView.alloc().initWithFrame_(NSMakeRect(0, 0, width, height))
    view.addSubview_(names)
    view.addSubview_(scroll)
    view.addSubview_(divider)
    return view


def table_item(rows, summary, columns, size_key):
    header = [(title, NSColor.secondaryLabelColor()) for title, _, _ in columns]
    # 没有该字段的行（如币本位抵押、查询失败的占位行）不是持仓，排在最后
    ordered = sorted(rows, key=lambda row: row.get(size_key) or ZERO, reverse=True)
    lines = [
        (FONT, header),
        (BOLD_FONT, cells(summary, columns)),
        *((FONT, cells(row, columns)) for row in ordered),
    ]
    item = rumps.MenuItem(f"{columns[0][0]}明细", callback=lambda _: None)
    item._menuitem.setView_(table_view(lines, divider_after=1))
    return item


def parent_items(groups):
    labels = [(label, NSColor.labelColor()) for label, _ in groups]
    days = [cells(summary, (("", "day", "pnl"),)) for _, summary in groups]
    name_width = max(text_width(text) for text, _ in labels)
    style = paragraph_style(
        tab_stops(
            [max(text_width(text) for ((text, _),) in days)], name_width + COLUMN_GAP
        )
    )
    items = []
    for label, day in zip(labels, days):
        item = rumps.MenuItem(label[0])
        tabbed_day = [(f"\t{text}", color) for text, color in day]
        title = attributed([(FONT, [label, *tabbed_day])], style, False)
        item._menuitem.setAttributedTitle_(title)
        items.append(item)
    return items


def headline(spot, contract):
    if spot is None and contract is None:
        return "₿ 未取得 ⚠"
    if spot is None:
        return f"₿ 仅合约 {round(contract):,} ⚠"
    if contract is None:
        return f"₿ 仅现货 {round(spot):,} ⚠"
    return f"₿ {round(spot + contract):,}"


@dataclass
class Snapshot:
    updated_at: datetime
    groups: tuple
    titles: dict
    warnings: list[str]

    def detail_items(self):
        _, _, overview_summary, _, _ = self.groups[0]
        value = overview_summary["value"]
        amount = "未取得" if value is None else f"{value:,.0f} USDT"
        header = rumps.MenuItem(f"总资产  {amount}")
        header._menuitem.setAttributedTitle_(
            attributed(
                [(BOLD_FONT, [(header.title, NSColor.labelColor())])],
                paragraph_style([]),
                False,
            )
        )

        parents = parent_items(
            [(label, summary) for label, _, summary, _, _ in self.groups]
        )
        for parent, (_, rows, summary, columns, size_key) in zip(parents, self.groups):
            parent.add(table_item(rows, summary, columns, size_key))
        return [header, rumps.separator, *parents]


def fetch_snapshot(client):
    started = datetime.now(UTC)
    client.deadline = time.monotonic() + REFRESH_TIMEOUT
    warnings = []
    try:
        data, market = collect(client, started, warnings, menubar=True)
    finally:
        client.deadline = None
    if core_data_missing(data):
        raise QueryError("现货与合约接口均无响应，请检查网络或 binance-cli 配置")
    if started.date() != datetime.now(UTC).date():
        raise QueryError("已跨 UTC 零点，需重新刷新")

    spot, contract, funding = daily_breakdown(data, market)
    overview_rows, summary = overview(data, market)
    spot_totals = spot_summary(spot)
    contract_totals = contract_summary(contract, funding)
    days = (spot_totals["day"], contract_totals["day"])
    groups = (
        (
            "总览",
            overview_rows,
            dict(summary, day=total(days)),
            OVERVIEW_COLUMNS,
            "value",
        ),
        ("现货", spot, spot_totals, SPOT_COLUMNS, "value"),
        ("合约", contract, contract_totals, CONTRACT_COLUMNS, "notional"),
    )
    btc = spot_row("BTC", ZERO, market)
    for label, value in (
        ("总资产", summary["value"]),
        ("现货今日盈亏", days[0]),
        ("合约今日盈亏", days[1]),
        ("BTC 价格", btc["price"]),
    ):
        if value is None:
            warnings.append(f"{label}未完整取得")
    return Snapshot(
        started, groups, dict(pnl=headline(*days), btc=btc_headline(btc)), warnings
    )


def btc_headline(btc):
    if btc["price"] is None:
        return "₿ ⚠"
    return f"₿ {btc['price']:,.0f} {FORMATTERS['percent'](btc['change'])}"


def failure_reason(error):
    detail = str(error) if isinstance(error, QueryError) else type(error).__name__
    return f"查询失败：{detail}"


class StatusItemClickHandler(NSObject):
    # 菜单挂在图标上时，系统会吞掉单击；摘掉菜单后由这里分流：
    # 按住 ⌥ 切换顶栏，其余点击临时挂回菜单并展开，效果与原来的单击一致
    def initWithApp_(self, app):
        self = objc.super(StatusItemClickHandler, self).init()
        self.app = app
        return self

    def statusItemClicked_(self, sender):
        # 图标由系统场景托管，转交来的鼠标事件不带修饰键（实测 ⌥ 按住时仍为 0），
        # 所以直接读键盘当前状态
        if NSEvent.modifierFlags() & NSEventModifierFlagOption:
            self.app.toggle_title_mode()
            return
        item = self.app._nsapp.nsstatusitem
        item.setMenu_(self.app.status_menu)
        item.button().performClick_(None)  # 菜单收起后才返回
        item.setMenu_(None)


class PnlApp(rumps.App):
    def __init__(self, client):
        super().__init__("币安今日盈亏", title="₿ …", quit_button=None)
        self.client = client
        self.loading = False
        self.last_report = None
        self.last_complete = None
        self.click_handler = None
        self.status_menu = None
        self.defaults = NSUserDefaults.standardUserDefaults()
        saved_minutes = self.defaults.integerForKey_(REFRESH_MINUTES_KEY)
        self.refresh_minutes = (
            saved_minutes
            if saved_minutes in REFRESH_MINUTES_OPTIONS
            else DEFAULT_REFRESH_MINUTES
        )
        saved_mode = self.defaults.stringForKey_(TITLE_MODE_KEY)
        self.title_mode = saved_mode if saved_mode in TITLE_MODES else "pnl"
        self.titles = None
        self.timer = None
        self.start_timer()

    def start_timer(self):
        # rumps 的 Timer 启动即触发一次，切换频率后会立即刷新并按新间隔重建菜单
        if self.timer:
            self.timer.stop()
        self.timer = rumps.Timer(self.refresh, self.refresh_minutes * 60)
        self.timer.start()

    def set_refresh_minutes(self, minutes):
        self.refresh_minutes = minutes
        self.defaults.setInteger_forKey_(minutes, REFRESH_MINUTES_KEY)
        self.start_timer()

    def frequency_menu(self):
        parent = rumps.MenuItem(f"刷新频率：{self.refresh_minutes} 分钟")
        for minutes in REFRESH_MINUTES_OPTIONS:
            item = rumps.MenuItem(
                f"{minutes} 分钟",
                callback=lambda _, minutes=minutes: self.set_refresh_minutes(minutes),
            )
            item.state = int(minutes == self.refresh_minutes)
            parent.add(item)
        return parent

    def update_title(self):
        if self.titles:
            self.title = self.titles[self.title_mode]

    def set_title_mode(self, mode):
        # 只换顶部文字和勾选状态，不重建菜单，避免打断进行中的刷新
        self.title_mode = mode
        self.defaults.setObject_forKey_(mode, TITLE_MODE_KEY)
        self.update_title()
        self.title_parent.title = f"顶栏显示：{TITLE_MODES[mode]}（⌥ 点击图标可切换）"
        for key, item in self.title_items.items():
            item.state = int(key == mode)

    def toggle_title_mode(self):
        modes = list(TITLE_MODES)
        self.set_title_mode(modes[(modes.index(self.title_mode) + 1) % len(modes)])

    def install_click_handler(self):
        # 状态栏图标在 run() 之后才创建，只在第一次刷新结果到达时接管一次
        if self.click_handler is not None:
            return
        item = self._nsapp.nsstatusitem
        self.status_menu = item.menu()
        self.click_handler = StatusItemClickHandler.alloc().initWithApp_(self)
        item.setMenu_(None)
        button = item.button()
        button.setTarget_(self.click_handler)
        button.setAction_("statusItemClicked:")
        button.sendActionOn_(NSEventMaskLeftMouseUp | NSEventMaskRightMouseUp)

    def title_menu(self):
        self.title_parent = rumps.MenuItem(
            f"顶栏显示：{TITLE_MODES[self.title_mode]}（⌥ 点击图标可切换）"
        )
        self.title_items = {}
        for mode, label in TITLE_MODES.items():
            item = rumps.MenuItem(
                label, callback=lambda _, mode=mode: self.set_title_mode(mode)
            )
            item.state = int(mode == self.title_mode)
            self.title_parent.add(item)
            self.title_items[mode] = item
        return self.title_parent

    def refresh(self, _=None):
        if self.loading:
            return
        self.loading = True
        threading.Thread(target=self.load, daemon=True).start()

    def load(self):
        start = time.monotonic()
        try:
            result = fetch_snapshot(self.client)
            logging.info(
                "刷新耗时 %.1fs，数据缺口 %d 项",
                time.monotonic() - start,
                len(result.warnings),
            )
        except Exception as error:  # 后台线程异常若不兜住，菜单栏会永远停在加载中
            logging.error(
                "刷新失败 %s，耗时 %.1fs",
                type(error).__name__,
                time.monotonic() - start,
            )
            result = error
        callAfter(self.show, result)

    def show(self, result):
        self.loading = False
        # 有保存名系统才会记住 ⌘ 拖动后的图标位置；状态栏图标在 run() 之后才创建
        self._nsapp.nsstatusitem.setAutosaveName_("binance-pnl")
        self.install_click_handler()
        self.menu.clear()
        if isinstance(result, Exception):
            items = [rumps.MenuItem(failure_reason(result))]
            self.titles = None
            self.title = "₿ ⚠"
            if self.last_report:
                items.extend(self.report_items(self.last_report, stale=True))
        else:
            self.last_report = result
            if not result.warnings:
                self.last_complete = result
            items = self.report_items(result)
        self.menu = [
            *items,
            rumps.separator,
            self.title_menu(),
            self.frequency_menu(),
            rumps.MenuItem("立即刷新", callback=self.refresh, key="r"),
            rumps.MenuItem("退出", callback=rumps.quit_application, key="q"),
        ]

    def report_items(self, report, stale=False):
        items = []
        now = datetime.now(UTC)
        updated = report.updated_at.astimezone()
        self.titles = report.titles.copy()
        if stale:
            minutes = max(0, int((now - report.updated_at).total_seconds() // 60))
            age = f"{minutes} 分钟前" if minutes else "不到 1 分钟前"
            items.append(rumps.MenuItem(f"以下为 {age}的数据"))
            if report.updated_at.date() != now.date():
                self.titles["pnl"] = "₿ 昨日或更早"
        if stale or report.warnings:
            self.titles = {
                mode: title if title.endswith("⚠") else f"{title} ⚠"
                for mode, title in self.titles.items()
            }
        self.update_title()
        items.extend(report.detail_items())
        items.extend(
            [
                rumps.separator,
                rumps.MenuItem(f"查询于 {updated:%m-%d %H:%M:%S}（UTC 0 点起算）"),
            ]
        )
        if report.warnings:
            gaps = rumps.MenuItem(f"数据缺口 {len(report.warnings)} 项")
            for warning in report.warnings:
                gaps.add(rumps.MenuItem(warning, callback=lambda _: None))
            items.append(gaps)
            if self.last_complete:
                previous = self.last_complete
                history = rumps.MenuItem(
                    f"上次完整数据 {previous.updated_at.astimezone():%m-%d %H:%M:%S}"
                )
                for item in previous.detail_items():
                    history.add(item)
                items.append(history)
        return items


def try_lock(handle):
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


def take_over_running_instance(path=LOCK_PATH):
    """只保留一个菜单栏实例：新进程结束持锁的旧进程后接管，重启时不必先手动关旧的。

    返回的文件句柄须一直保持打开；进程退出时系统自动释放锁。
    """
    handle = path.open("a+")
    if not try_lock(handle):
        # 锁被持有说明持锁进程仍在运行，文件里的 PID 就是它自己写入的
        handle.seek(0)
        pid = handle.read().strip()
        if pid.isdigit():
            try:
                os.kill(int(pid), signal.SIGTERM)
            except ProcessLookupError:
                pass
        deadline = time.monotonic() + TAKEOVER_TIMEOUT
        while not try_lock(handle):
            if time.monotonic() > deadline:
                raise SystemExit(
                    f"旧的菜单栏进程（PID {pid}）未退出，请手动结束后重试。"
                )
            time.sleep(0.1)
    handle.seek(0)
    handle.truncate()
    handle.write(str(os.getpid()))
    handle.flush()
    return handle


def main():
    executable = shutil.which("binance-cli")
    if not executable:
        raise SystemExit("未找到 binance-cli，请先安装并激活只读 profile。")
    lock = take_over_running_instance()  # noqa: F841  持有到进程退出
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(message)s")
    PnlApp(Binance(executable, timeout=8)).run()


if __name__ == "__main__":
    main()
