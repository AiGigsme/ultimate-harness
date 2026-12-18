# Task-container image with the `uh` binary on PATH.
# Pass the harness profile/model/key at runtime via environment variables.
FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git python3 ripgrep \
 && rm -rf /var/lib/apt/lists/*
COPY uh /usr/local/bin/uh
COPY uh_agent.sh /usr/local/bin/uh_agent.sh
RUN chmod +x /usr/local/bin/uh /usr/local/bin/uh_agent.sh
WORKDIR /app
ENV HARNESS_HOME=/root/.ultimate-harness
ENTRYPOINT ["/usr/local/bin/uh"]
