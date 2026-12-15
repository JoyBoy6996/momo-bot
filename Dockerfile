FROM rust:1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
RUN cargo test && cargo build --release
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* && useradd --system --uid 10001 momo
COPY --from=builder /app/target/release/momo-bot /usr/local/bin/momo-bot
USER 10001
EXPOSE 10000
CMD ["momo-bot"]
