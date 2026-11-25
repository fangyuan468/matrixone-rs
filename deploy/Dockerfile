FROM golang:1.25.7-bookworm AS go_toolchain

FROM rust:1.97.1-bookworm AS build
COPY --from=go_toolchain /usr/local/go /usr/local/go
ENV PATH="/usr/local/go/bin:${PATH}"
# The pinned base already has rustc/cargo; avoid rustup syncing unused components.
ENV RUSTUP_TOOLCHAIN=1.97.1
ARG STORAGE=redb
RUN if [ "$STORAGE" = rocks-sql ]; then apt-get update && apt-get install -y --no-install-recommends libclang-dev && rm -rf /var/lib/apt/lists/*; fi
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml go.mod go.sum ./
COPY crates ./crates
COPY cmd ./cmd
COPY internal ./internal
COPY api ./api
RUN case "$STORAGE" in rocks-sql) features="--features rocks-sql"; tags="-tags=mors_rocks";; redb) features=""; tags="";; *) exit 2;; esac \
    && cargo build --release --locked -p mors-bridge $features \
    && native_hash=$(sha256sum target/release/libmors_bridge.a | cut -d' ' -f1) \
    && CGO_ENABLED=1 CGO_CFLAGS="-O2 -g" go build $tags -trimpath -ldflags="-s -w -buildid=$native_hash" -o /out/mors ./cmd/mors \
    && /out/mors version \
    && cd /out && sha256sum mors > mors.sha256

FROM debian:bookworm-slim
ARG MORS_REVISION=unknown
LABEL org.opencontainers.image.title="mo-rust" \
      org.opencontainers.image.description="Go MySQL gateway with the Rust mo-rust kernel" \
      org.opencontainers.image.revision="${MORS_REVISION}"
COPY --from=build /out/mors /usr/local/bin/mors
COPY --from=build /out/mors.sha256 /usr/local/share/mors/mors.sha256
RUN install -d -o 10001 -g 10001 /var/lib/mors
USER 10001:10001
VOLUME ["/var/lib/mors"]
EXPOSE 6001
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=3s --start-period=10s --retries=12 \
    CMD ["mors", "ping", "--listen", "127.0.0.1:6001", "--user", "root"]
ENTRYPOINT ["/usr/local/bin/mors"]
CMD ["serve", "--data", "/var/lib/mors", "--listen", "0.0.0.0:6001", "--allow-non-loopback", "--user", "root", "--transaction-isolation", "READ-COMMITTED"]
