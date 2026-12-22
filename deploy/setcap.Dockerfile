# Optional Linux-only deployment helper. Mount only the staged binary.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libcap2-bin \
    && rm -rf /var/lib/apt/lists/*
ENTRYPOINT ["/usr/sbin/setcap", "cap_net_bind_service=ep", "/candidate"]
