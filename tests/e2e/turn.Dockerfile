# The browser tests' machine with a TURN server and a firewall. Build it where node, bash and the
# browser's libraries are: docker build -t uur-core-turn --build-arg BASE=<that image> -f turn.Dockerfile .
ARG BASE
FROM ${BASE}
USER root
RUN apt-get update && apt-get install -y --no-install-recommends coturn nftables openssl libnss3-tools iproute2 && rm -rf /var/lib/apt/lists/*
