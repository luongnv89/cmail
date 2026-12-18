.PHONY: build test test-app lint install

build:
	@cargo build --release --locked

test:
	@bash scripts/test.sh

# The desktop crate's tests; its parity tests run the cmail built here against the app.
test-app:
	@cargo build --locked
	@cd desktop && CMAIL_BIN="$(CURDIR)/target/debug/cmail" cargo test --locked

lint:
	@cargo fmt --check
	@cargo clippy --all-targets --locked -- -D warnings
	@shellcheck -x install.sh scripts/*.sh tests/install_test.sh

install:
	@cargo install --path . --locked
