FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends qemu-system-x86 seabios e2fsprogs && rm -rf /var/lib/apt/lists/*
