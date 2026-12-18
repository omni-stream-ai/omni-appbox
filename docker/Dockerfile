FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        chromium \
        chromium-sandbox \
        imagemagick \
        python3 \
        xdotool \
        xvfb \
        ca-certificates \
        fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 1000 --create-home --home-dir /profile --shell /usr/sbin/nologin appbox

COPY entrypoint.sh /usr/local/bin/appbox-browser-entrypoint
RUN chmod 0755 /usr/local/bin/appbox-browser-entrypoint

USER 1000:1000
WORKDIR /project
ENV HOME=/profile \
    DISPLAY=:99

ENTRYPOINT ["/usr/local/bin/appbox-browser-entrypoint"]
