# Cross-compiles the arm64 binary:
# docker build -f tests/audio/arm64.Dockerfile --output out/arm64 .
FROM rust:1-trixie AS build
RUN dpkg --add-architecture arm64 && apt-get update && apt-get install -y --no-install-recommends \
    gcc-aarch64-linux-gnu g++-aarch64-linux-gnu libc6-dev-arm64-cross libasound2-dev:arm64 pkg-config cmake
RUN rustup target add aarch64-unknown-linux-gnu
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY vendor vendor
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=target-arm64,target=/src/target \
    cargo build --release --locked --target aarch64-unknown-linux-gnu \
    && mkdir /out && cp target/aarch64-unknown-linux-gnu/release/multisendspin /out/

FROM scratch
COPY --from=build /out/multisendspin /
