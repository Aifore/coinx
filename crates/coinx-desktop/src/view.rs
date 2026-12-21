use crate::format::{Amount, money, number, percent};
use crate::{State, Tab};
use chrono::Local;
use coinx_core::{Group, Portfolio, Row};
use rune::tok::{Theme, theme, type_};
use rune::{Color, Cx, El, ScrollSpec, TextStyle, col, el, row, text};
use rust_decimal::prelude::ToPrimitive;

fn label(title: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(title.into())
        .font(TextStyle::new(size, weight))
        .color(color)
}

fn button(
    key: &'static str,
    title: &str,
    selected: bool,
    t: Theme,
    action: impl Fn(&mut State) + 'static,
) -> El {
    let fg = if selected { t.text } else { t.text_secondary };
    row()
        .key(key)
        .role("button")
        .label(title)
        .focusable(true)
        .center()
        .h(30.0)
        .px(13.0)
        .radius(7.0)
        .fill(if selected {
            t.text.alpha(0.09)
        } else {
            Color::default()
        })
        .hover_fill(t.text.alpha(0.13))
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            tx.instant();
            action(s);
        })
        .child(label(title, 13.0, if selected { 600.0 } else { 500.0 }, fg))
}

fn movement(value: Amount, neutral: Color, dark: bool) -> Color {
    match value.map(|v| v.cmp(&Default::default())) {
        Some(std::cmp::Ordering::Greater) => Color::srgb(if dark { 0x5be2b5 } else { 0x007656 }),
        Some(std::cmp::Ordering::Less) => Color::srgb(if dark { 0xff8a84 } else { 0xc03340 }),
        _ => neutral,
    }
}

fn summary(p: &Portfolio, historical: bool, width: f32) -> El {
    let white = Color::srgb(0xf5f9ff);
    let dim = Color::srgb(0xa9b6c9);
    let large: f32 = if width >= 980.0 { 30.0 } else { 24.0 };
    let mut strip = row()
        .w_full()
        .h(114.0)
        .radius(14.0)
        .fill(Color::srgb(0x142238))
        .center_y()
        .px(24.0);
    for (i, (title, value)) in [
        ("总资产  /  USDT", p.overview.summary.value),
        (
            if historical {
                "当日估算盈亏"
            } else {
                "今日估算盈亏"
            },
            p.overview.summary.day,
        ),
        ("现货盈亏", p.spot.summary.day),
        ("合约盈亏", p.contract.summary.day),
    ]
    .into_iter()
    .enumerate()
    {
        let color = if i == 0 {
            white
        } else {
            movement(value, white, true)
        };
        let amount = money(value, i != 0);
        let max_size = if i < 2 { large } else { large - 6.0 };
        let size = max_size.min((width - 110.0) / (4.0 * 0.65 * amount.chars().count() as f32));
        if i == 2 {
            strip = strip.child(el().size(1.0, 56.0).fill(white.alpha(0.16)));
        }
        let mut metric = col().gap(8.0).grow(1.0).w(0.0);
        if i >= 2 {
            metric = metric.px(18.0);
        }
        strip = strip.child(
            metric.child(label(title, 12.0, 500.0, dim)).child(
                row()
                    .h(36.0)
                    .center_y()
                    .child(label(amount, size, 600.0, color)),
            ),
        );
    }
    strip
}

struct Cell {
    content: String,
    signed: Amount,
}

fn cells(tab: Tab, r: &Row) -> Vec<Cell> {
    let plain = |content| Cell {
        content,
        signed: None,
    };
    let change = |v| Cell {
        content: percent(v, true),
        signed: v,
    };
    let pnl = |v: Amount| Cell {
        content: money(v, true),
        signed: v,
    };
    let quantity = plain(format!("{}{}", number(r.quantity), r.quantity_unit));
    match tab {
        Tab::Overview => vec![
            quantity,
            plain(number(r.price)),
            plain(money(r.value, false)),
            plain(percent(r.share, false)),
        ],
        Tab::Spot => vec![
            quantity,
            plain(number(r.price)),
            plain(money(r.value, false)),
            change(r.change),
            pnl(r.day),
        ],
        Tab::Contract => {
            let mut fields = vec![
                quantity,
                plain(number(r.entry)),
                plain(number(r.mark)),
                plain(money(r.notional, false)),
                plain(money(r.margin, false)),
                pnl(r.pnl),
                change(r.roi),
                pnl(r.day),
            ];
            if r.name.ends_with(" 抵押") {
                for field in &mut fields[..7] {
                    *field = plain("—".into());
                }
            }
            fields
        }
        Tab::Warnings => vec![],
    }
}

fn table(group: &Group, tab: Tab, width: f32, t: Theme, dark: bool, historical: bool) -> El {
    let day = if historical {
        "当日盈亏"
    } else {
        "今日盈亏"
    };
    let headers: &[&str] = match tab {
        Tab::Overview => &["数量", "现价", "市值", "占比"],
        Tab::Spot => &["数量", "现价", "市值", "涨幅", day],
        Tab::Contract => &[
            "数量",
            "开仓价",
            "标记价",
            "仓位价值",
            "保证金",
            "浮盈",
            "回报率",
            day,
        ],
        Tab::Warnings => unreachable!(),
    };
    let names = std::iter::once(&group.summary).chain(&group.rows);
    let mut lines = vec![
        headers
            .iter()
            .map(|h| Cell {
                content: h.to_string(),
                signed: None,
            })
            .collect::<Vec<_>>(),
    ];
    lines.extend(names.clone().map(|r| cells(tab, r)));

    let name_width = names
        .clone()
        .map(|r| {
            r.name
                .chars()
                .map(|c| if c.is_ascii() { 8 } else { 14 })
                .sum::<usize>()
        })
        .max()
        .unwrap_or_default()
        .clamp(105, 300) as f32
        + 34.0;
    let mut widths: Vec<f32> = (0..headers.len())
        .map(|i| {
            let len = lines
                .iter()
                .map(|row| row[i].content.chars().count())
                .max()
                .unwrap_or_default();
            (len as f32 * 8.0 + 26.0).max(86.0)
        })
        .collect();
    let spare = (width - name_width - widths.iter().sum::<f32>()).max(0.0) / headers.len() as f32;
    for w in &mut widths {
        *w += spare;
    }

    let name_title = if tab == Tab::Contract {
        "合约"
    } else {
        "币种"
    };
    let mut symbols = col().w(name_width);
    let mut amounts = col().w(widths.iter().sum());
    for (i, (name, fields)) in std::iter::once(name_title)
        .chain(names.map(|r| r.name.as_str()))
        .zip(lines)
        .enumerate()
    {
        let bg = match i {
            0 => t.text.alpha(0.05),
            1 => t.text.alpha(0.08),
            i if i % 2 == 1 => t.text.alpha(0.026),
            _ => Color::default(),
        };
        let height = if i == 0 { 36.0 } else { 44.0 };
        let fg = if i == 0 { t.text_secondary } else { t.text };
        let font = if i == 0 {
            type_::LABEL
        } else if i == 1 {
            type_::TITLE
        } else {
            type_::BODY
        };
        let line = || row().h(height).center_y().fill(bg);
        symbols = symbols.child(
            line().px(16.0).child(
                text(name.to_owned())
                    .font(if i > 1 { type_::TITLE } else { font })
                    .color(fg),
            ),
        );
        let mut values = line().w(widths.iter().sum());
        for (j, (field, w)) in fields.into_iter().zip(&widths).enumerate() {
            let value = text(field.content)
                .font(if i == 0 { font } else { font.mono() })
                .color(movement(field.signed, fg, dark));
            let mut cell = row().w(*w).px(13.0).center_y().justify_end();
            if tab == Tab::Overview
                && j == 3
                && i >= 2
                && *w >= 145.0
                && let Some(share) = group.rows[i - 2].share.and_then(|v| v.to_f32())
                && (0.0..=100.0).contains(&share)
            {
                let track = (*w - 105.0).min(104.0);
                let color = Color::srgb(if dark { 0x5be2b5 } else { 0x008165 });
                cell = cell.justify_between().child(
                    el().size(track, 5.0)
                        .radius(2.5)
                        .fill(t.text.alpha(0.09))
                        .child(
                            el().size(track * share / 100.0, 5.0)
                                .radius(2.5)
                                .fill(color),
                        ),
                );
            }
            values = values.child(cell.child(value));
        }
        amounts = amounts.child(values);
    }
    let mut list = col()
        .key(format!("list-{name_title}-{}", headers.len()))
        .grow(1.0)
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(
            row().w_full().child(symbols).child(
                row()
                    .key("data")
                    .scroll_x()
                    .scroll_x_wheel(true)
                    .min_w(0.0)
                    .grow(1.0)
                    .shrink()
                    .child(amounts),
            ),
        );
    if group.rows.is_empty() {
        list = list.child(
            row()
                .center()
                .h(88.0)
                .child(text("暂无持仓").color(t.text_secondary)),
        );
    }
    list
}

fn header(s: &State, t: Theme, warning: Color) -> El {
    let mut logo = row()
        .key("coinx-logo")
        .size(30.0, 30.0)
        .radius(8.0)
        .fill(Color::srgb(0x142238));
    for (x, h) in [(7.0, 7.0), (13.0, 12.0), (19.0, 17.0)] {
        logo = logo.child(
            el().absolute(x, 23.0 - h)
                .size(4.0, h)
                .radius(2.0)
                .fill(Color::srgb(0x65e1bd)),
        );
    }
    let mut header = row()
        .h(38.0)
        .gap(10.0)
        .center_y()
        .child(logo)
        .child(label("Coinx", 23.0, 700.0, t.text))
        .child(
            text(if cfg!(feature = "preview") {
                "币安  /  模拟数据"
            } else {
                "币安  /  只读"
            })
            .font(type_::LABEL)
            .color(t.text_secondary),
        )
        .child(el().grow(1.0));
    if let Some(snap) = s.displayed() {
        let time = snap
            .time
            .with_timezone(&Local)
            .format("%m-%d %H:%M:%S")
            .to_string();
        let old = s.history || s.error.is_some() || snap.stale();
        let status = if s.history {
            "上次完整数据"
        } else if old {
            "历史数据"
        } else {
            "更新于"
        };
        header = header.child(label(
            format!("{status}  {time}"),
            12.0,
            500.0,
            if old { warning } else { t.text_secondary },
        ));
    }
    if s.requests.is_some() {
        header = header.child(
            button(
                "refresh",
                if s.loading {
                    "刷新中…"
                } else {
                    "立即刷新"
                },
                true,
                t,
                State::refresh,
            )
            .disabled(s.loading),
        );
    }
    header
}

fn navigation(s: &State, p: &Portfolio, t: Theme) -> El {
    let mut nav = row().gap(5.0).center_y();
    for (key, title, tab) in [
        ("overview", "资产总览", Tab::Overview),
        ("spot", "现货", Tab::Spot),
        ("contract", "合约", Tab::Contract),
    ] {
        nav = nav.child(button(key, title, s.tab == tab, t, move |s| s.tab = tab));
    }
    nav = nav.child(el().grow(1.0));
    if !p.warnings.is_empty() {
        nav = nav.child(button(
            "warnings",
            &format!("数据缺口  {}", p.warnings.len()),
            s.tab == Tab::Warnings,
            t,
            |s| s.tab = Tab::Warnings,
        ));
    }
    if s.can_compare() {
        nav = nav.child(button(
            "history",
            if s.history {
                "返回本次查询"
            } else {
                "上次完整数据"
            },
            s.history,
            t,
            |s| {
                s.history = !s.history;
                if s.tab == Tab::Warnings {
                    s.tab = Tab::Overview;
                }
            },
        ));
    }
    nav
}

pub fn window(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = theme(dark);
    let width = cx.window_size().0 - 48.0;
    let warning = Color::srgb(if dark { 0xffbc68 } else { 0xa05200 });
    let top = if cx.titlebar_inset() > 0.0 {
        32.0
    } else {
        18.0 + cx.full_screen_top_inset()
    };
    let mut root = col()
        .w_full()
        .h_full()
        .fill(t.bg)
        .px(24.0)
        .pt(top)
        .pb(18.0)
        .gap(14.0)
        .child(header(s, t, warning));
    if let Some(error) = &s.error {
        root = root.child(label(format!("刷新失败　{error}"), 13.0, 500.0, warning).wrap());
    }

    let Some(snap) = s.displayed() else {
        let msg = if s.loading {
            "正在查询账户、持仓和行情…"
        } else {
            "暂无可显示的数据"
        };
        return root.child(
            col()
                .grow(1.0)
                .center()
                .child(text(msg).font(type_::BODY).color(t.text_secondary)),
        );
    };

    let p = &snap.portfolio;
    let historical = s.history || snap.stale() || s.error.is_some();
    root = root
        .child(summary(p, historical, width))
        .child(navigation(s, p, t));
    let body = match s.tab {
        Tab::Warnings => {
            let mut list = col()
                .key("warnings-list")
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .gap(12.0)
                .scroll(ScrollSpec::default());
            for reason in &p.warnings {
                list = list.child(label(reason, 13.0, 500.0, warning).wrap());
            }
            list
        }
        tab => {
            let group = match tab {
                Tab::Overview => &p.overview,
                Tab::Spot => &p.spot,
                Tab::Contract => &p.contract,
                _ => unreachable!(),
            };
            table(group, tab, width, t, dark, historical)
        }
    };
    let note = match s.tab {
        Tab::Contract => "合约盈亏含资金费及抵押币变动，浮盈按标记价计算",
        Tab::Warnings => "未取得的金额不按零计算，历史数据不会补入本次合计",
        _ => "盈亏从 UTC 00:00 起估算，未完整扣除日内交易和费用",
    };
    root.child(body).child(
        row()
            .justify_between()
            .child(text(note).font(type_::LABEL).color(t.text_secondary))
            .child(
                text(format!("单位 USDT    ·    每 {} 分钟刷新", s.minutes))
                    .font(type_::LABEL)
                    .color(t.text_secondary),
            ),
    )
}

pub fn preview() -> State {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../coinx-binance/tests/fixtures/binance-cli");
    let (data, market, issues) = crate::Client::new(path).collect(1_735_732_800_000);
    assert!(issues.is_empty(), "{issues:?}");
    let mut state = State {
        minutes: 5,
        ..Default::default()
    };
    state.finish(Ok(crate::Snapshot {
        time: chrono::Utc::now(),
        portfolio: crate::calculate(&data, &market),
    }));
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn logo_clears_window_buttons_and_reclaims_space_in_full_screen() {
        let chrome = rune::Chrome::default();
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let logo_top = |inset| {
            let mut rt = Runtime::new(State::default(), window, (820.0, 490.0), env);
            rt.set_titlebar_inset(inset);
            rt.frame(0.0);
            rt.presented("coinx-logo").unwrap().0[1]
        };
        let [_, y, _, height] = chrome.traffic_light_rects().unwrap()[0];
        let windowed = logo_top(chrome.titlebar_inset());
        assert!(windowed >= y + height + 12.0);
        assert!(logo_top(0.0) < windowed);
    }

    #[test]
    fn tabs_and_snapshot_controls_are_clickable() {
        let mut state = preview();
        let mut partial = Portfolio::default();
        partial.warnings.push("无法取得持仓".into());
        state.finish(Ok(crate::Snapshot {
            time: chrono::Utc::now(),
            portfolio: partial,
        }));
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(state, window, (820.0, 490.0), env);
        rt.frame(0.0);
        for (key, tab, history) in [
            ("warnings", Tab::Warnings, false),
            ("history", Tab::Overview, true),
            ("contract", Tab::Contract, true),
            ("spot", Tab::Spot, true),
            ("history", Tab::Spot, false),
        ] {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.tab == tab, "{key}");
            assert_eq!(rt.state.history, history);
        }
    }
}
