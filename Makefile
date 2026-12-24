PREFIX ?= $(HOME)/.local

build:
	cargo build --release

test:
	cargo test -p deduper-core

install: build
	install -Dm755 target/release/deduper $(PREFIX)/bin/deduper
	install -Dm755 target/release/deduper-gtk $(PREFIX)/bin/deduper-gtk
	install -Dm644 data/dev.deduper.Deduper.desktop $(PREFIX)/share/applications/dev.deduper.Deduper.desktop
	install -Dm644 data/dev.deduper.Deduper.service $(PREFIX)/share/dbus-1/services/dev.deduper.Deduper.service
	sed -i 's|/usr/bin/deduper-gtk|$(PREFIX)/bin/deduper-gtk|' $(PREFIX)/share/dbus-1/services/dev.deduper.Deduper.service
	install -Dm644 data/dev.deduper.Deduper.metainfo.xml $(PREFIX)/share/metainfo/dev.deduper.Deduper.metainfo.xml
	install -Dm644 data/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg $(PREFIX)/share/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg
	install -Dm644 data/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg $(PREFIX)/share/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg
	for s in 16 24 32 48 64 128 256 512; do install -Dm644 data/icons/hicolor/$${s}x$${s}/apps/dev.deduper.Deduper.png $(PREFIX)/share/icons/hicolor/$${s}x$${s}/apps/dev.deduper.Deduper.png; done
	install -Dm644 data/systemd/deduper-check.service $(PREFIX)/lib/systemd/user/deduper-check.service
	install -Dm644 data/systemd/deduper-check.timer $(PREFIX)/lib/systemd/user/deduper-check.timer
	sed -i 's|/usr/bin/deduper|$(PREFIX)/bin/deduper|' $(PREFIX)/lib/systemd/user/deduper-check.service
	install -Dm644 data/man/deduper.1 $(PREFIX)/share/man/man1/deduper.1
	mkdir -p $(PREFIX)/share/bash-completion/completions $(PREFIX)/share/zsh/site-functions $(PREFIX)/share/fish/vendor_completions.d
	target/release/deduper completions bash > $(PREFIX)/share/bash-completion/completions/deduper
	target/release/deduper completions zsh > $(PREFIX)/share/zsh/site-functions/_deduper
	target/release/deduper completions fish > $(PREFIX)/share/fish/vendor_completions.d/deduper.fish
	-gtk-update-icon-cache -q -f -t $(PREFIX)/share/icons/hicolor 2>/dev/null || true

uninstall:
	rm -f $(PREFIX)/bin/deduper $(PREFIX)/bin/deduper-gtk $(PREFIX)/share/applications/dev.deduper.Deduper.desktop \
		$(PREFIX)/share/dbus-1/services/dev.deduper.Deduper.service \
		$(PREFIX)/share/icons/hicolor/scalable/apps/dev.deduper.Deduper.svg $(PREFIX)/share/icons/hicolor/symbolic/apps/dev.deduper.Deduper-symbolic.svg \
		$(PREFIX)/share/icons/hicolor/*x*/apps/dev.deduper.Deduper.png $(PREFIX)/share/metainfo/dev.deduper.Deduper.metainfo.xml \
		$(PREFIX)/lib/systemd/user/deduper-check.service $(PREFIX)/lib/systemd/user/deduper-check.timer $(PREFIX)/share/man/man1/deduper.1 \
		$(PREFIX)/share/bash-completion/completions/deduper $(PREFIX)/share/zsh/site-functions/_deduper $(PREFIX)/share/fish/vendor_completions.d/deduper.fish
	@# A cache that still lists the removed icons hides those of a system-wide install.
	-gtk-update-icon-cache -q -f -t $(PREFIX)/share/icons/hicolor 2>/dev/null || true

deb: build
	./scripts/build-deb.sh

e2e:
	./tests/e2e/run_all.sh

fixtures:
	./scripts/make-fixtures.sh /tmp/deduper-fixtures

pot:
	./scripts/update-po.sh

rpm: build
	./scripts/build-rpm.sh

flatpak:
	flatpak-builder --user --install --force-clean build-flatpak packaging/flatpak/dev.deduper.Deduper.yml

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --release -- -D warnings

.PHONY: build test deb e2e install uninstall fixtures pot rpm flatpak lint
