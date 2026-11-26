PREFIX ?= $(HOME)/.local

build:
	cargo build --release

test:
	cargo test -p deduper-core

install: build
	install -Dm755 target/release/deduper $(PREFIX)/bin/deduper
	install -Dm755 target/release/deduper-gtk $(PREFIX)/bin/deduper-gtk
	install -Dm644 data/dev.deduper.Deduper.desktop $(PREFIX)/share/applications/dev.deduper.Deduper.desktop
	install -Dm644 data/dev.deduper.Deduper.metainfo.xml $(PREFIX)/share/metainfo/dev.deduper.Deduper.metainfo.xml
	install -Dm644 data/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg $(PREFIX)/share/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg
	install -Dm644 data/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg $(PREFIX)/share/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg
	for s in 16 24 32 48 64 128 256 512; do install -Dm644 data/icons/hicolor/$${s}x$${s}/apps/dev.deduper.Deduper.png $(PREFIX)/share/icons/hicolor/$${s}x$${s}/apps/dev.deduper.Deduper.png; done
	-gtk-update-icon-cache -q -t $(PREFIX)/share/icons/hicolor 2>/dev/null || true

uninstall:
	rm -f $(PREFIX)/bin/deduper $(PREFIX)/bin/deduper-gtk $(PREFIX)/share/applications/dev.deduper.Deduper.desktop \
		$(PREFIX)/share/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg $(PREFIX)/share/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg \
		$(PREFIX)/share/icons/hicolor/*x*/apps/dev.deduper.Deduper.png $(PREFIX)/share/metainfo/dev.deduper.Deduper.metainfo.xml

deb: build
	./scripts/build-deb.sh

e2e:
	./tests/e2e/run_all.sh

fixtures:
	./scripts/make-fixtures.sh /tmp/deduper-fixtures

.PHONY: build test deb e2e install uninstall fixtures
