# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS build
ARG TARGETARCH
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake clang libclang-dev ninja-build $(if [ "$TARGETARCH" = amd64 ]; then printf nasm; fi) \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY admin-ui/ admin-ui/
COPY public/ public/
COPY assets/ assets/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=mypay-target-$TARGETARCH,target=/build/target,sharing=locked \
    cargo build --locked --release && cp target/release/mypay /mypay

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    chromium fonts-noto-core ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/*
ENV CHROME_PATH=/usr/bin/chromium
WORKDIR /app
COPY --from=build /mypay /usr/local/bin/mypay
COPY LICENSE ./
HEALTHCHECK CMD ["mypay", "healthcheck"]
CMD ["mypay"]
