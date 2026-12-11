MUSL_TARGET ?= x86_64-unknown-linux-musl

.PHONY: all build release static test fmt clippy clean

all: build

build:
	cargo build --workspace

release:
	cargo build --release --workspace

static:
	cargo build --release --target $(MUSL_TARGET) --workspace

test:
	cargo test --workspace

fmt:
	cargo fmt --all

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

clean:
	cargo clean
