SHELL := /bin/sh
.DEFAULT_GOAL := help

.PHONY: help binance binance-bar desktop app

APP := target/Coinx.app/Contents
RUST_BIN = $(dir $(shell rustup which rustc))

help:
	@printf '%s\n' \
	  'Coinx 常用命令' \
	  '  make desktop      构建并打开 Rust + Rune 桌面版' \
	  '  make app          仅打包 target/Coinx.app' \
	  '  make binance      在终端输出币安只读持仓报告' \
	  '  make binance-bar  在 Mac 菜单栏显示币安今日盈亏'

desktop: app
	@open target/Coinx.app

app:
	PATH="$(RUST_BIN):$$PATH" cargo build --locked --release -p coinx-desktop
	@mkdir -p $(APP)/MacOS $(APP)/Resources
	@cp crates/coinx-desktop/Info.plist $(APP)/
	@cp crates/coinx-desktop/Coinx.icns $(APP)/Resources/
	@cp target/release/coinx-desktop $(APP)/MacOS/Coinx
	@codesign --force --sign - target/Coinx.app
	@codesign --verify --strict target/Coinx.app

binance:
	@python3 scripts/binance/binance_report.py

binance-bar:
	@nohup uv run scripts/binance/binance_menubar.py < /dev/null > /tmp/binance_menubar.log 2>&1 &
	@echo '菜单栏已在后台启动，日志：/tmp/binance_menubar.log'
