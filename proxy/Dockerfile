FROM docker.io/library/rust:1.100.1-alpine3.24@sha256:8dff9d92dbf2ec89a5f1dca2cc9f1e8fff245268023e8697a1c219c5c175f31d AS source
RUN apk add --no-cache curl musl-dev patch
WORKDIR /upstream
RUN curl --fail --silent --show-error --location \
      https://codeload.github.com/ChainSafe/docker-socket-policy/tar.gz/427070d7acf87c8f6d8467c2e978f227d43b3c6b \
      -o /tmp/proxy.tar.gz \
    && echo "0c5e9aae2e88cbbd58bf8f0558509d6cd9254e8f2f2f1d9d526a24ccd8db8337  /tmp/proxy.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/proxy.tar.gz --strip-components=1 \
    && rm /tmp/proxy.tar.gz
COPY 0001-reserve-runtime-container-names.patch /tmp/proxy.patch
RUN patch -p1 < /tmp/proxy.patch
WORKDIR /upstream/rs

FROM source AS test
RUN cargo test --locked

FROM source AS build
RUN cargo build --locked --release

FROM scratch
COPY --from=build /upstream/rs/target/release/docker-socket-policy /docker-socket-policy
COPY --from=source /upstream/LICENSE /LICENSE
USER 65532:65532
ENTRYPOINT ["/docker-socket-policy"]
