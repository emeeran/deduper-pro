PREFIX ?= $(HOME)/.local

build:
	cargo build --release

test:
	cargo test -p deduper-core

install: build
	install -Dm755 target/release/deduper $(PREFIX)/bin/deduper
	install -Dm755 target/release/deduper-gtk $(PREFIX)/bin/deduper-gtk
	install -Dm644 data/dev.deduper.Deduper.desktop $(PREFIX)/share/applications/dev.deduper.Deduper.desktop

uninstall:
	rm -f $(PREFIX)/bin/deduper $(PREFIX)/bin/deduper-gtk $(PREFIX)/share/applications/dev.deduper.Deduper.desktop

e2e:
	./tests/e2e/run_all.sh

fixtures:
	./scripts/make-fixtures.sh /tmp/deduper-fixtures

.PHONY: build test e2e install uninstall fixtures
