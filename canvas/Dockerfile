FROM ghcr.io/openhands/agent-canvas:1.57.0@sha256:729e55e26cc3f325aa61ec8155405f695057f6cadec6f1d6596941c7c1df3fc3
USER root
COPY runtime-network.patch /tmp/runtime-network.patch
RUN patch --directory=/usr/local/lib/python3.13/site-packages --strip=1 < /tmp/runtime-network.patch \
    && rm /tmp/runtime-network.patch \
    && printf '%s\n' '#!/bin/sh' 'exec python -m openhands.agent_server "$@"' > /usr/local/bin/openhands-agent-server \
    && chmod 755 /usr/local/bin/openhands-agent-server
USER openhands
