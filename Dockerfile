# SPDX-License-Identifier: GPL-3.0-only
# Builds with Docker or Podman: docker build -t fusionstitch .
FROM docker.io/library/rust:1-slim-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM docker.io/library/debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ffmpeg \
 && rm -rf /var/lib/apt/lists/*
COPY LICENSE /usr/share/doc/fusionstitch/LICENSE
COPY --from=build /src/target/release/fusionstitch /usr/local/bin/
USER 10001:10001
WORKDIR /tmp
EXPOSE 8080
ENTRYPOINT ["fusionstitch"]
# Listens on every address inside the container. Publish it on 127.0.0.1 only.
CMD ["serve", "--listen", "0.0.0.0:8080"]
