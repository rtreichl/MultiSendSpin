# The image that is shipped plus what the tests need, see run.sh. For a comparison with the C# version:
#   docker build -t mss-test-baseline --build-arg BASE=ghcr.io/chrisuthe/multiroom-audio:dev -f tests/audio/Dockerfile .
ARG BASE=multisendspin
FROM multisendspin AS ours
FROM $BASE
# apt refuses to work without the plugins that our image leaves out.
RUN apt-get update && apt-get install -y -f --no-install-recommends && apt-get install -y --no-install-recommends \
    procps gcc libc6-dev libpulse-dev pulseaudio-utils python3 python3-venv
RUN python3 -m venv /venv && /venv/bin/pip install --no-cache-dir 'aiosendspin[server]==14.0.0' numpy
COPY tests/audio/monrec.c /tests/
RUN gcc -O2 -Wall -Werror -o /usr/local/bin/monrec /tests/monrec.c -lpulse
COPY --from=ours /usr/local/bin/multisendspin /usr/local/bin/
COPY tests/audio/*.py tests/audio/player.sh /tests/
ENTRYPOINT []
