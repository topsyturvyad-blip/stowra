FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked --package stowra-api

FROM debian:bookworm-slim
COPY --from=build /src/target/release/stowra-api /src/target/release/demo /usr/local/bin/
USER nobody
ENV STOWRA_LISTEN=0.0.0.0:8080
EXPOSE 8080
CMD ["stowra-api"]
