# Builds cluster-master. Workers run as a plain binary on the host (they need Docker and git there).
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p cluster-master

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 cluster
COPY --from=build /src/target/release/cluster-master /usr/local/bin/cluster-master
USER cluster
EXPOSE 8080
ENTRYPOINT ["cluster-master", "/etc/ai-cluster/master.toml"]
