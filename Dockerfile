# syntax=docker/dockerfile:1

FROM rust:1.100.1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p booking-http --features store-postgres --bin bookingd

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/bookingd /usr/local/bin/bookingd
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["bookingd"]
CMD ["serve", "--bind", "0.0.0.0:8080"]
