# syntax=docker/dockerfile:1
FROM rust:1.99.0-alpine AS build
RUN apk add --no-cache build-base
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY web ./web
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release && cp target/release/pocket /pocket
RUN mkdir /data && chown 65532:65532 /data

FROM scratch
COPY --from=build /pocket /pocket
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
ENV POCKET_DATA=/data POCKET_ADDR=0.0.0.0:8080
EXPOSE 8080
VOLUME ["/data"]
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s CMD ["/pocket", "healthcheck"]
ENTRYPOINT ["/pocket"]
