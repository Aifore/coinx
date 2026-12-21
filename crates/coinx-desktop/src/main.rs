mod format;
mod tray;
mod view;

use chrono::{DateTime, Utc};
use coinx_binance::Client;
use coinx_core::{Portfolio, calculate};
use rune::{App, AppHandle, AppSpec, Key, PowerEvent, Tray};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

const ID: &str = "app.coinx.desktop";
const INTERVALS: [u64; 6] = [1, 2, 5, 15, 30, 60];

#[derive(Default, Clone, Copy, PartialEq)]
enum Tab {
    #[default]
    Overview,
    Spot,
    Contract,
    Warnings,
}

struct Snapshot {
    time: DateTime<Utc>,
    portfolio: Portfolio,
}

impl Snapshot {
    fn fetch(client: &mut Client) -> Result<Self, String> {
        let time = Utc::now();
        let (data, market, warnings) = client.collect(time.timestamp_millis());
        if time.date_naive() != Utc::now().date_naive() {
            return Err("已跨 UTC 零点，请重新刷新".into());
        }
        if ["spot", "positions", "usds"]
            .iter()
            .all(|key| data[*key].is_null())
        {
            return Err(format!(
                "现货与合约均无响应，{}",
                warnings
                    .first()
                    .map_or("请检查网络和只读账户", String::as_str)
            ));
        }
        let mut portfolio = calculate(&data, &market);
        portfolio.warnings.extend(warnings);
        Ok(Self { time, portfolio })
    }

    fn stale(&self) -> bool {
        self.time.date_naive() != Utc::now().date_naive()
    }
}

#[derive(Default)]
struct State {
    current: Option<Rc<Snapshot>>,
    complete: Option<Rc<Snapshot>>,
    error: Option<String>,
    history: bool,
    tab: Tab,
    loading: bool,
    minutes: u64,
    btc: bool,
    tray: Option<Tray>,
    requests: Option<Sender<Duration>>,
}

impl State {
    fn displayed(&self) -> Option<&Snapshot> {
        if self.history {
            &self.complete
        } else {
            &self.current
        }
        .as_deref()
    }

    fn can_compare(&self) -> bool {
        self.complete.is_some()
            && self
                .current
                .as_ref()
                .is_some_and(|s| !s.portfolio.warnings.is_empty())
    }

    fn finish(&mut self, result: Result<Snapshot, String>) {
        self.loading = false;
        self.history = false;
        match result {
            Ok(snapshot) => {
                let snapshot = Rc::new(snapshot);
                if snapshot.portfolio.warnings.is_empty() {
                    self.complete = Some(snapshot.clone());
                    if self.tab == Tab::Warnings {
                        self.tab = Tab::Overview;
                    }
                }
                self.current = Some(snapshot);
                self.error = None;
            }
            Err(reason) => self.error = Some(reason),
        }
        self.sync_tray();
        if let Some(tx) = &self.requests {
            let until_midnight = 86_400 - Utc::now().timestamp().rem_euclid(86_400) as u64;
            let _ = tx.send(Duration::from_secs((self.minutes * 60).min(until_midnight)));
        }
    }

    fn refresh(&mut self) {
        if self.loading {
            return;
        }
        if let Some(tx) = &self.requests {
            self.loading = tx.send(Duration::ZERO).is_ok();
            if !self.loading {
                self.error = Some("后台查询已停止，请重新启动 Coinx".into());
            }
            self.sync_tray();
        }
    }
}

fn executable() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let cargo = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo/bin"));
    std::env::split_paths(&path)
        .chain(cargo)
        .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .filter(|path| path.is_absolute())
        .map(|dir| dir.join("binance-cli"))
        .find(|path| path.is_file())
}

fn worker(handle: AppHandle<State>, requests: Receiver<Duration>) {
    let mut client = None;
    while let Ok(delay) = requests.recv() {
        if !delay.is_zero() {
            match requests.recv_timeout(delay) {
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    handle.update(|state, _| state.refresh());
                    continue;
                }
                Ok(_) => {}
            }
        }
        if client.is_none() {
            client = executable().map(Client::new);
        }
        let result = match &mut client {
            Some(client) => Snapshot::fetch(client),
            None => Err("未找到 binance-cli，请安装并配置只读账户后刷新".into()),
        };
        handle.update(move |state, tx| {
            tx.instant();
            state.finish(result);
        });
    }
}

fn main() {
    let app = App::new(AppSpec {
        min_size: Some((820.0, 490.0)),
        on_key: Some(|s: &mut State, event, tx| {
            match event.key {
                Key::Command('r') => s.refresh(),
                Key::Command('w') => tx.close_window(),
                Key::Command('q') => tx.quit(),
                _ => return false,
            }
            true
        }),
        ..AppSpec::new("Coinx", (1080.0, 660.0), State::default, view::window)
    });

    if cfg!(feature = "preview") {
        app.with_state(view::preview()).run();
        return;
    }

    if !rune::single_instance(ID) {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let mut state = State {
        requests: Some(tx),
        ..Default::default()
    };
    state.read_settings();
    let app = match tray::install(app.handle()) {
        Ok(tray) => {
            state.tray = Some(tray);
            app.keep_running().release_gpu_when_closed()
        }
        Err(error) => {
            eprintln!("菜单栏不可用：{error}");
            app
        }
    };
    let handle = app.handle();
    std::thread::spawn(move || worker(handle, rx));
    state.refresh();
    app.with_state(state)
        .on_power(|state, event, _| {
            if matches!(event, PowerEvent::DidWake { user: true }) {
                state.refresh();
            }
        })
        .run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_partial_and_last_complete_separate() {
        let mut state = State::default();
        let now = Utc::now();
        let mut portfolio = Portfolio::default();
        portfolio.overview.summary.value = Some(100.into());
        state.finish(Ok(Snapshot {
            time: now,
            portfolio,
        }));
        let mut partial = Portfolio::default();
        partial.warnings.push("缺少现货".into());
        state.finish(Ok(Snapshot {
            time: now,
            portfolio: partial,
        }));
        assert!(state.can_compare());
        assert_eq!(
            state.displayed().unwrap().portfolio.overview.summary.value,
            None
        );
        state.history = true;
        assert_eq!(
            state.displayed().unwrap().portfolio.overview.summary.value,
            Some(100.into())
        );
        state.finish(Err("离线".into()));
        assert!(!state.history);
        assert!(state.title().contains('⚠'));
    }

    #[test]
    fn stale_pnl_is_never_today() {
        let mut state = State::default();
        state.finish(Ok(Snapshot {
            time: Utc::now() - chrono::Duration::days(1),
            portfolio: Portfolio::default(),
        }));
        assert_eq!(state.title(), "₿ 昨日或更早 ⚠");
    }
}
