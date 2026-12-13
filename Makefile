.PHONY: build check check-docker clean inventory mo-tester mo-regression mo-regression-suite restore-wire-crash

# cgo does not track external static archive/header changes in its Go build cache.
# Tie both the cgo compile and the final Go link to the archive and header digest.
NATIVE_ID = $$(python3 -c 'import hashlib,pathlib; h=hashlib.file_digest(open("target/release/libmors_bridge.a","rb"),"sha256"); h.update(pathlib.Path("api/native/mors.h").read_bytes()); print(h.hexdigest())')
# The main Go module's maintained packages are under cmd/ and internal/.
# Do not include disposable Go sources left under the Rust target directory.
GO_PACKAGES = ./cmd/... ./internal/...
STORAGE ?= rocks-sql
ifneq ($(STORAGE),rocks-sql)
$(error Unsupported STORAGE=$(STORAGE), expected rocks-sql)
endif
# `make check` skips the single-threaded thin LTO in Cargo.toml.
# `make build` does not set these, so release binaries stay fully optimized.
CHECK_RELEASE_ENV = CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
STAGE_BRIDGE = python3 scripts/stage_bridge_archive.py
CHECK_IMAGE ?= mors-check:local
# A linked worktree's `.git` file points at this absolute directory. Mount it
# at the same path inside the container so `git ls-files` can open it.
CHECK_GIT_COMMON_DIR = $(shell git rev-parse --path-format=absolute --git-common-dir)
# Colima/Docker Desktop cannot use the host's 127.0.0.1 proxy. Rewrite it to
# the host gateway when the variables are present. Empty on a direct network.
CHECK_DOCKER_HTTP_PROXY = $(shell python3 -c 'import os; v=os.environ.get("http_proxy") or os.environ.get("HTTP_PROXY") or ""; print(v.replace("127.0.0.1","host.docker.internal").replace("localhost","host.docker.internal"))')
CHECK_DOCKER_HTTPS_PROXY = $(shell python3 -c 'import os; v=os.environ.get("https_proxy") or os.environ.get("HTTPS_PROXY") or ""; print(v.replace("127.0.0.1","host.docker.internal").replace("localhost","host.docker.internal"))')

build:
	cargo build --release --locked -p mors-bridge
	$(STAGE_BRIDGE)
	mkdir -p bin
	native_id=$(NATIVE_ID) && CGO_ENABLED=1 CGO_CFLAGS="$${CGO_CFLAGS:--O2 -g} -DMORS_NATIVE_BUILD_ID=$$native_id" go build -ldflags="-buildid=$$native_id" -o bin/mors ./cmd/mors

check:
	python3 scripts/code_inventory.py > /dev/null
	python3 -m unittest discover -s scripts -p 'test_*.py'
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo check --locked -p mors-bridge --features restore-crash-test
	cargo test --workspace --locked
	$(CHECK_RELEASE_ENV) $(MAKE) build
	native_id=$(NATIVE_ID) && CGO_ENABLED=1 CGO_CFLAGS="$${CGO_CFLAGS:--O2 -g} -DMORS_NATIVE_BUILD_ID=$$native_id" go test -ldflags="-buildid=$$native_id" -race -count=1 $(GO_PACKAGES)
	CGO_ENABLED=1 go vet $(GO_PACKAGES)
	./bin/mors version

# Linux container gate. Bind-mount the source; keep Cargo and Go caches on
# named volumes (ext4 inside the VM). Test temp files use the container /tmp.
check-docker:
	docker build \
		--add-host=host.docker.internal:host-gateway \
		--build-arg HTTP_PROXY="$(CHECK_DOCKER_HTTP_PROXY)" \
		--build-arg HTTPS_PROXY="$(CHECK_DOCKER_HTTPS_PROXY)" \
		--build-arg http_proxy="$(CHECK_DOCKER_HTTP_PROXY)" \
		--build-arg https_proxy="$(CHECK_DOCKER_HTTPS_PROXY)" \
		-f deploy/Dockerfile.check -t $(CHECK_IMAGE) deploy
	docker run --rm \
		--add-host=host.docker.internal:host-gateway \
		--mount type=bind,source="$(CURDIR)",target="$(CURDIR)" \
		--mount type=bind,source="$(CHECK_GIT_COMMON_DIR)",target="$(CHECK_GIT_COMMON_DIR)",readonly \
		-w "$(CURDIR)" \
		-v mors-check-cargo-target:/cargo-target \
		-v mors-check-cargo-home:/cargo-home \
		-v mors-check-gocache:/go-cache \
		-v mors-check-gomod:/go-mod \
		-e CARGO_TARGET_DIR=/cargo-target \
		-e CARGO_HOME=/cargo-home \
		-e GOCACHE=/go-cache \
		-e GOMODCACHE=/go-mod \
		-e TMPDIR=/tmp \
		-e GOTMPDIR=/tmp \
		-e CARGO_TERM_COLOR=never \
		-e RUSTFLAGS="-C link-arg=-fuse-ld=lld" \
		-e NO_PROXY=localhost,127.0.0.1,::1 \
		-e no_proxy=localhost,127.0.0.1,::1 \
		-e HTTP_PROXY="$(CHECK_DOCKER_HTTP_PROXY)" \
		-e HTTPS_PROXY="$(CHECK_DOCKER_HTTPS_PROXY)" \
		-e http_proxy="$(CHECK_DOCKER_HTTP_PROXY)" \
		-e https_proxy="$(CHECK_DOCKER_HTTPS_PROXY)" \
		$(CHECK_IMAGE) \
		make check

inventory:
	python3 scripts/code_inventory.py --write docs/code-size-report.md

# Dedicated isolated native build for the deterministic SQL service kill test.
# Rebuild normally after this target before using the bridge outside this test.
restore-wire-crash:
	cargo build --release --locked -p mors-bridge --features restore-crash-test
	$(STAGE_BRIDGE)
	native_id=$(NATIVE_ID) && MORS_RUN_RESTORE_CRASH=1 CGO_ENABLED=1 CGO_CFLAGS="$${CGO_CFLAGS:--O2 -g} -DMORS_NATIVE_BUILD_ID=$$native_id" go test -ldflags="-buildid=$$native_id" -count=1 -v -run '^TestRocksRestoreWireCrash$$' ./internal/gateway

mo-tester:
	python3 scripts/prepare_mo_tester.py

mo-regression: build
	python3 scripts/mo_regression.py --mo-source "$(MO_SOURCE)" --scope "$(or $(SCOPE),.)" --label "$(LABEL)"

mo-regression-suite: build
	python3 scripts/mo_regression_suite.py --mo-source "$(MO_SOURCE)" --label "$(LABEL)"

clean:
	cargo clean
