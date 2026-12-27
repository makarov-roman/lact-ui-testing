export CARGO_TARGET_DIR ?= ./target
export CARGO_NET_GIT_FETCH_WITH_CLI ?= true
DESTDIR ?=
PREFIX ?= /usr/local

.PHONY: build-release
build-release:
	cargo build --release

.PHONY: build-debug
build-debug:
	cargo build

.PHONY: install
install:
	install -Dm755 $(CARGO_TARGET_DIR)/release/lact-ui-testing $(DESTDIR)$(PREFIX)/bin/lact-ui-testing

.PHONY: install-debug
install-debug:
	install -Dm755 $(CARGO_TARGET_DIR)/debug/lact-ui-testing $(DESTDIR)$(PREFIX)/bin/lact-ui-testing

.PHONY: uninstall
uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/lact-ui-testing
