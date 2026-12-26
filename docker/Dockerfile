# The image for Docker and for the Home Assistant add-on, amd64 and arm64:
#   docker build -t multisendspin -f docker/Dockerfile .
#   docker build -t multisendspin:arm64 --platform linux/arm64 -f docker/Dockerfile .
# Only the program: add --target program --output out
FROM --platform=$BUILDPLATFORM rust:1-trixie AS build
# The program is compiled for the other processor instead of emulating it, which takes far longer.
RUN dpkg --add-architecture arm64 && dpkg --add-architecture amd64 && apt-get update \
    && apt-get install -y --no-install-recommends cmake pkg-config \
        gcc-aarch64-linux-gnu g++-aarch64-linux-gnu libc6-dev-arm64-cross libasound2-dev:arm64 \
        gcc-x86-64-linux-gnu g++-x86-64-linux-gnu libc6-dev-amd64-cross libasound2-dev:amd64
RUN rustup target add aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu
ARG TARGETARCH
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
# Both processors are built at the same time, and cargo's lock is not in this folder. So one for each.
RUN --mount=type=cache,id=cargo-$TARGETARCH,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git-$TARGETARCH,target=/usr/local/cargo/git \
    --mount=type=cache,id=multisendspin-$TARGETARCH,target=/src/target \
    case $TARGETARCH in amd64) cpu=x86_64 ;; arm64) cpu=aarch64 ;; *) echo "Unsupported: $TARGETARCH"; exit 1 ;; esac \
    && export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=/usr/lib/$cpu-linux-gnu/pkgconfig \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    && cargo build --release --locked --target $cpu-unknown-linux-gnu \
    && mkdir /out && cp target/$cpu-unknown-linux-gnu/release/multisendspin /out/

FROM scratch AS program
COPY --from=build /out/multisendspin /

FROM debian:trixie-slim
# Debian lets PulseAudio pull in ALSA plugins with all video codecs. Nothing here uses them.
# curl, jq and ca-certificates: health check, Supervisor, updates. usbutils: diagnostics page.
RUN apt-get update && apt-get install -y --no-install-recommends \
        pulseaudio pulseaudio-utils libasound2t64 curl jq ca-certificates usbutils \
    && dpkg --purge --force-depends libasound2-plugins libavcodec61 libswresample5 libx264-164 libx265-215 \
        libcodec2-1.2 libsvtav1enc2 libaom3 libvpx9 librav1e0.7 libdav1d7 libjxl0.11 librsvg2-2 \
    && rm -rf /var/lib/apt/lists/* /var/cache/debconf/* /usr/share/doc /usr/share/man \
    && usermod -aG audio pulse && usermod -aG audio,dialout root \
    && mkdir -p /app/config /data /run/pulse
WORKDIR /app
COPY docker/pulse-system.pa /etc/pulse/system.pa
COPY docker/pulse-daemon.conf /etc/pulse/daemon.conf
COPY --chmod=755 docker/entrypoint.sh /entrypoint.sh
COPY LICENSE LICENSES.md /app/
COPY wwwroot /app/wwwroot
COPY --from=build /out/multisendspin /usr/local/bin/
ARG BUILD_SHA=unknown
ENV APP_BUILD_SHA=$BUILD_SHA DBUS_SESSION_BUS_ADDRESS=disabled PULSE_SERVER=unix:/run/pulse/native
EXPOSE 8096
HEALTHCHECK --interval=30s --timeout=10s --start-period=20s --retries=3 \
    CMD port=${WEB_PORT:-8096}; [ ! -f /run/multiroom-ingress-port ] || read -r port < /run/multiroom-ingress-port; curl -fs "http://localhost:$port/api/health"
ENTRYPOINT ["/entrypoint.sh"]
