# Runs both implementations next to the same PulseAudio, see run.sh.
FROM rust:1-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends libasound2-dev pkg-config
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY vendor vendor
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && mkdir /out && cp target/release/multisendspin /out/

FROM ghcr.io/chrisuthe/multiroom-audio:dev
RUN apt-get update && apt-get install -y --no-install-recommends \
    gcc libc6-dev libpulse-dev pulseaudio-utils python3 python3-venv
RUN python3 -m venv /venv && /venv/bin/pip install --no-cache-dir 'aiosendspin[server]==14.0.0' numpy
COPY tests/audio/monrec.c /tests/
RUN gcc -O2 -Wall -Werror -o /usr/local/bin/monrec /tests/monrec.c -lpulse
COPY --from=build /out/multisendspin /usr/local/bin/
COPY tests/audio/*.py tests/audio/player.sh /tests/
ENTRYPOINT []
