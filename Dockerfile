# Stage 1: Build embedded React 19 + Vite + Tailwind CSS dashboard
FROM node:22-bookworm-slim AS web-builder
WORKDIR /app/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build Rust release binary with embedded web/dist
FROM rust:1-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY assets ./assets
COPY src ./src
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --locked

# Stage 3: Minimal Debian Trixie runtime with CUPS, Avahi, IPP-USB, and legacy drivers
FROM debian:trixie-slim
ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    cups \
    cups-client \
    avahi-daemon \
    avahi-utils \
    dbus \
    ipp-usb \
    ghostscript \
    poppler-utils \
    usbutils \
    printer-driver-foo2zjs \
    printer-driver-brlaser \
    printer-driver-splix \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /etc/printbridge /var/lib/printbridge /var/run/dbus

COPY --from=rust-builder /app/target/release/printbridge /usr/bin/printbridge
RUN chmod 0755 /usr/bin/printbridge

EXPOSE 631/tcp 9100/tcp 5353/udp

ENTRYPOINT ["/usr/bin/printbridge"]
CMD ["serve"]
