FROM ghcr.io/openhands/agent-server:1.73.1-python@sha256:b3cd97e8080844fa57492c3e4d4c6468514a5aabaa02d92cba5cb3fa661f6667
USER root

# Bundles and checksums from https://static.devin.ai/cli/3000.17.20/manifest.json
RUN set -eu; \
    version=3000.17.20; \
    arch="$(uname -m)"; \
    case "$arch" in \
        x86_64) sha256=a78743a1469192f4d747a6bda4b20781b86d1c7820a4f85012eccb0e11edec18 ;; \
        aarch64) sha256=5d029c66ba12c87b300fb3b5b1635959a1afde421f2e7925d2857cf770a63125 ;; \
        *) echo "Unsupported Devin CLI architecture: $arch" >&2; exit 1 ;; \
    esac; \
    curl --fail --silent --show-error --location \
        "https://static.devin.ai/cli/$version/devin-$version-$arch-unknown-linux.tar.gz" \
        -o /tmp/devin.tar.gz; \
    echo "$sha256  /tmp/devin.tar.gz" | sha256sum -c -; \
    mkdir -p /opt/devin; \
    tar --extract --gzip --no-same-owner --file=/tmp/devin.tar.gz --directory=/opt/devin; \
    rm /tmp/devin.tar.gz; \
    ln -s /opt/devin/bin/devin /usr/local/bin/devin

USER openhands
