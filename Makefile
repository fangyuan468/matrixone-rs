.PHONY: build check clean

build:
	cargo build --release --locked -p mors-bridge
	mkdir -p bin
	CGO_ENABLED=1 go build -o bin/mors ./cmd/mors

check:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo test --workspace --locked
	$(MAKE) build
	CGO_ENABLED=1 go test -race ./...
	CGO_ENABLED=1 go vet ./...
	./bin/mors version

clean:
	cargo clean
