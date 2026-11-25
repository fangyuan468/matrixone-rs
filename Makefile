.PHONY: build check clean experiments inventory mo-tester mo-regression mo-regression-suite

# cgo does not track external static archive/header changes in its Go build cache.
# Tie both the cgo compile and the final Go link to the archive and header digest.
NATIVE_ID = $$(python3 -c 'import hashlib,pathlib; h=hashlib.file_digest(open("target/release/libmors_bridge.a","rb"),"sha256"); h.update(pathlib.Path("api/native/mors.h").read_bytes()); print(h.hexdigest())')
# The main Go module's maintained packages are under cmd/ and internal/.
# Do not include disposable Go sources left under the Rust target directory.
GO_PACKAGES = ./cmd/... ./internal/...
STORAGE ?= redb
ifeq ($(STORAGE),rocks-sql)
STORAGE_FEATURES = --features rocks-sql
STORAGE_TAGS = -tags mors_rocks
else ifneq ($(STORAGE),redb)
$(error Unsupported STORAGE=$(STORAGE), expected redb or rocks-sql)
endif

build:
	cargo build --release --locked -p mors-bridge $(STORAGE_FEATURES)
	mkdir -p bin
	native_id=$(NATIVE_ID) && CGO_ENABLED=1 CGO_CFLAGS="$${CGO_CFLAGS:--O2 -g} -DMORS_NATIVE_BUILD_ID=$$native_id" go build -ldflags="-buildid=$$native_id" $(STORAGE_TAGS) -o bin/mors ./cmd/mors

check:
	python3 scripts/code_inventory.py > /dev/null
	python3 -m unittest discover -s scripts -p 'test_*.py'
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets --locked $(STORAGE_FEATURES) -- -D warnings
	cargo test --workspace --locked $(STORAGE_FEATURES)
	$(MAKE) build
	native_id=$(NATIVE_ID) && CGO_ENABLED=1 CGO_CFLAGS="$${CGO_CFLAGS:--O2 -g} -DMORS_NATIVE_BUILD_ID=$$native_id" go test $(STORAGE_TAGS) -ldflags="-buildid=$$native_id" -race -count=1 $(GO_PACKAGES)
	CGO_ENABLED=1 go vet $(STORAGE_TAGS) $(GO_PACKAGES)
	./bin/mors version

inventory:
	python3 scripts/code_inventory.py --write docs/code-size-report.md

mo-tester:
	python3 scripts/prepare_mo_tester.py

mo-regression: build
	python3 scripts/mo_regression.py --mo-source "$(MO_SOURCE)" --scope "$(or $(SCOPE),.)" --label "$(LABEL)"

mo-regression-suite: build
	python3 scripts/mo_regression_suite.py --mo-source "$(MO_SOURCE)" --label "$(LABEL)"

clean:
	cargo clean

# Optional MO_SOURCE audits the upstream import graph without modifying it.
experiments:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
	cargo test --workspace --all-features --locked
	cd experiments/mysql-auth-probe && go run -mod=readonly .
	python3 experiments/run.py $(if $(MO_SOURCE),--mo-source "$(MO_SOURCE)")
