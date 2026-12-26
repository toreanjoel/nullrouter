# nr alone in an image, for nr relay and nr share: docs/share.md has the commands.
# Building takes about 2 GB of memory: on a small VPS use the program itself.
FROM rust:1.85-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM scratch
COPY --from=build /src/target/release/nr /nr
# Its settings, to keep when the container is replaced.
ENV NR_HOME=/data
VOLUME /data
ENTRYPOINT ["/nr"]
