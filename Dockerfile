FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
WORKDIR /app
COPY --from=build /src/target/release/athenaeum /usr/local/bin/athenaeum
COPY templates ./templates
COPY static ./static
VOLUME /data
ENV ATHENAEUM_DB=/data/athenaeum.db
EXPOSE 8000
CMD ["athenaeum"]
