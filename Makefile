APP_ID := com.local.thunderman
BIN := target/release/thunderman
LOCAL_BIN := $(HOME)/.local/bin
LOCAL_ICON_DIR := $(HOME)/.local/share/icons/hicolor
LOCAL_ICON := $(LOCAL_ICON_DIR)/scalable/apps/$(APP_ID).svg
LOCAL_DESKTOP := $(HOME)/.local/share/applications/$(APP_ID).desktop
PREFIX ?= /usr/local
DATADIR ?= /usr/share
DESTDIR ?=
SYSTEM_BIN := $(DESTDIR)$(PREFIX)/bin/thunderman
SYSTEM_ICON := $(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/$(APP_ID).svg
SYSTEM_DESKTOP := $(DESTDIR)$(DATADIR)/applications/$(APP_ID).desktop

.PHONY: all build test install uninstall install-system uninstall-system

all: build

build:
	cargo build --release

test:
	cargo test

install: build
	install -Dm755 $(BIN) $(LOCAL_BIN)/thunderman
	install -Dm644 dist/icons/$(APP_ID).svg $(LOCAL_ICON)
	-gtk-update-icon-cache -f -t $(LOCAL_ICON_DIR) 2>/dev/null
	mkdir -p $(HOME)/.local/share/applications
	sed "s|^Exec=.*|Exec=$(LOCAL_BIN)/thunderman|" dist/$(APP_ID).desktop > $(LOCAL_DESKTOP)
	-update-desktop-database $(HOME)/.local/share/applications 2>/dev/null
	@echo "Installed to $(LOCAL_BIN)/thunderman"

uninstall:
	rm -f $(LOCAL_BIN)/thunderman $(LOCAL_ICON) $(LOCAL_DESKTOP)
	-gtk-update-icon-cache -f -t $(LOCAL_ICON_DIR) 2>/dev/null
	-update-desktop-database $(HOME)/.local/share/applications 2>/dev/null
	@echo "Removed user-local install"

install-system:
	@if [ "$$(id -u)" -ne 0 ]; then \
		echo "Run as root: sudo make install-system" >&2; \
		exit 1; \
	fi
	@if [ ! -x $(BIN) ]; then \
		echo "Build first: make build" >&2; \
		exit 1; \
	fi
	install -Dm755 $(BIN) $(SYSTEM_BIN)
	install -Dm644 dist/icons/$(APP_ID).svg $(SYSTEM_ICON)
	mkdir -p $(DESTDIR)$(DATADIR)/applications
	sed "s|^Exec=.*|Exec=$(PREFIX)/bin/thunderman|" dist/$(APP_ID).desktop > $(SYSTEM_DESKTOP)
	-gtk-update-icon-cache -f -t $(DESTDIR)$(DATADIR)/icons/hicolor 2>/dev/null
	-update-desktop-database $(DESTDIR)$(DATADIR)/applications 2>/dev/null
	@echo "Installed system-wide to $(PREFIX)/bin/thunderman"

uninstall-system:
	@if [ "$$(id -u)" -ne 0 ]; then \
		echo "Run as root: sudo make uninstall-system" >&2; \
		exit 1; \
	fi
	rm -f $(SYSTEM_BIN) $(SYSTEM_ICON) $(SYSTEM_DESKTOP)
	-gtk-update-icon-cache -f -t $(DESTDIR)$(DATADIR)/icons/hicolor 2>/dev/null
	-update-desktop-database $(DESTDIR)$(DATADIR)/applications 2>/dev/null
	@echo "Removed system-wide install"
