.PHONY: all web build test lint clean deb

VERSION ?= 0.1.0
ARCH ?= amd64

all: web build

web:
	cd web && npm install && npm run build

build: web
	cargo build --release

test: web
	cargo test

lint: web
	cargo clippy --all-targets -- -D warnings

deb: build
	./scripts/build-deb.sh $(VERSION) $(ARCH) target/release/printbridge dist

clean:
	cargo clean
	rm -rf web/dist dist
