use crate::format::{headline, integer, money};
use crate::{AppHandle, ID, INTERVALS, State, Tab};
use objc2_app_kit::{NSEvent, NSEventModifierFlags};
use objc2_foundation::{NSUserDefaults, ns_string};
use rune::{Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};

impl State {
    pub fn read_settings(&mut self) {
        let defaults = NSUserDefaults::standardUserDefaults();
        let minutes = defaults.integerForKey(ns_string!("binancePnlRefreshMinutes")) as u64;
        self.minutes = if INTERVALS.contains(&minutes) {
            minutes
        } else {
            5
        };
        self.btc = defaults.boolForKey(ns_string!("showBtc"));
    }

    fn toggle_title(&mut self) {
        self.btc = !self.btc;
        NSUserDefaults::standardUserDefaults().setBool_forKey(self.btc, ns_string!("showBtc"));
        self.sync_tray();
    }

    pub fn title(&self) -> String {
        let Some(snapshot) = &self.current else {
            return if self.error.is_some() {
                "₿ ⚠"
            } else {
                "₿ …"
            }
            .into();
        };
        if snapshot.stale() && !self.btc {
            return "₿ 昨日或更早 ⚠".into();
        }
        let mut title = headline(&snapshot.portfolio, self.btc);
        if snapshot.stale() || self.error.is_some() || !snapshot.portfolio.warnings.is_empty() {
            title.push_str(" ⚠");
        }
        title
    }

    pub fn sync_tray(&self) {
        let Some(tray) = &self.tray else { return };
        tray.set_title(self.title());
        let mut menu = Vec::new();
        if let Some(snapshot) = &self.current {
            let p = &snapshot.portfolio;
            let amount = p.overview.summary.value;
            let unit = if amount.is_some() { " USDT" } else { "" };
            menu.push(TrayItem::action(
                "overview",
                format!("总资产  {}{unit}", integer(amount)),
            ));
            let day = if snapshot.stale() { "历史" } else { "今日" };
            for (id, label, group) in [("spot", "现货", &p.spot), ("contract", "合约", &p.contract)]
            {
                menu.push(TrayItem::action(
                    id,
                    format!("{label}{day}  {}", money(group.summary.day, true)),
                ));
            }
            let time = snapshot
                .time
                .with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string();
            let source = if self.error.is_some() {
                "刷新失败，保留"
            } else {
                "查询于"
            };
            menu.push(TrayItem::action("time", format!("{source} {time}")).enabled(false));
            if !p.warnings.is_empty() {
                menu.push(TrayItem::action(
                    "warnings",
                    format!("数据缺口  {}", p.warnings.len()),
                ));
            }
        } else {
            menu.push(TrayItem::action("overview", "打开 Coinx"));
        }
        menu.extend([
            TrayItem::Separator,
            TrayItem::submenu(
                "顶栏显示",
                [
                    TrayItem::check("pnl", "今日盈亏", !self.btc),
                    TrayItem::check("btc", "BTC 价格", self.btc),
                ],
            ),
            TrayItem::submenu(
                format!("刷新频率  {} 分钟", self.minutes),
                INTERVALS.map(|m| {
                    TrayItem::check(m.to_string(), format!("{m} 分钟"), m == self.minutes)
                }),
            ),
            TrayItem::action(
                "refresh",
                if self.loading {
                    "刷新中…"
                } else {
                    "立即刷新"
                },
            )
            .enabled(!self.loading),
            TrayItem::action("quit", "退出 Coinx"),
        ]);
        tray.set_menu(menu);
    }
}

pub fn install(handle: AppHandle<State>) -> Result<Tray, TrayError> {
    let icon = TrayIcon::rgba(1, 1, vec![0; 4])
        .point_size(1.0, 1.0)
        .template(true);
    let spec = TraySpec::new(ID, "Coinx", icon).tooltip("打开 Coinx · ⌥ 点击切换顶栏 · 右键设置");
    Tray::new(spec, move |event| match event {
        TrayEvent::Activate { .. } => {
            if NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Option) {
                handle.update(|s, _| s.toggle_title());
            } else {
                handle.open();
            }
        }
        TrayEvent::Menu(id) => match id.as_str() {
            "quit" => handle.quit(),
            "refresh" => handle.update(|s, _| s.refresh()),
            "pnl" | "btc" => handle.update(move |s, _| {
                if s.btc != (id == "btc") {
                    s.toggle_title();
                }
            }),
            "overview" | "spot" | "contract" | "warnings" => {
                handle.update(move |s, tx| {
                    tx.instant();
                    s.history = false;
                    s.tab = match id.as_str() {
                        "spot" => Tab::Spot,
                        "contract" => Tab::Contract,
                        "warnings" => Tab::Warnings,
                        _ => Tab::Overview,
                    };
                });
                handle.open();
            }
            _ => {
                if let Ok(m) = id.parse::<u64>()
                    && INTERVALS.contains(&m)
                {
                    handle.update(move |s, _| {
                        s.minutes = m;
                        NSUserDefaults::standardUserDefaults()
                            .setInteger_forKey(m as isize, ns_string!("binancePnlRefreshMinutes"));
                        s.sync_tray();
                        s.refresh();
                    });
                }
            }
        },
        _ => {}
    })
}
