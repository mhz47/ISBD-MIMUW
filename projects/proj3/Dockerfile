FROM rust:1.90-bookworm AS build
WORKDIR /build
COPY projects/proj2/Cargo.toml projects/proj2/Cargo.toml
COPY projects/proj2/src projects/proj2/src
COPY projects/proj3/Cargo.toml projects/proj3/Cargo.lock projects/proj3/
COPY projects/proj3/src projects/proj3/src
COPY projects/proj3/apps/server.rs projects/proj3/apps/server.rs
WORKDIR /build/projects/proj3
RUN cargo build --locked --release --bin isbd-server

FROM debian:bookworm-slim
COPY --from=build /build/projects/proj3/target/release/isbd-server /usr/local/bin/isbd-server
RUN install -d -o 10001 -g 10001 /var/lib/isbd
ENV ISBD_ADDR=0.0.0.0:8080 ISBD_DATA_DIR=/var/lib/isbd
EXPOSE 8080
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/isbd-server"]
