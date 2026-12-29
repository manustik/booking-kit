# syntax=docker/dockerfile:1
#
# Multi-arch image built from the native build platform (no QEMU emulation): the arm64 binary is
# cross-compiled with gcc-aarch64-linux-gnu and copied into the target-platform runtime image.

FROM --platform=$BUILDPLATFORM rust:1.100.1-bookworm AS builder
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) \
        rustup target add x86_64-unknown-linux-gnu; \
        cargo build --release --locked -p booking-http --features store-postgres \
          --bin bookingd --target x86_64-unknown-linux-gnu; \
        install -D target/x86_64-unknown-linux-gnu/release/bookingd /out/bookingd ;; \
      arm64) \
        rustup target add aarch64-unknown-linux-gnu; \
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc; \
        export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc; \
        export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar; \
        cargo build --release --locked -p booking-http --features store-postgres \
          --bin bookingd --target aarch64-unknown-linux-gnu; \
        install -D target/aarch64-unknown-linux-gnu/release/bookingd /out/bookingd ;; \
      *) \
        echo "unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /out/bookingd /usr/local/bin/bookingd
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["bookingd"]
CMD ["serve", "--bind", "0.0.0.0:8080"]
