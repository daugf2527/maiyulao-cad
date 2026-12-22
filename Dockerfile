# Multi-stage Pure-Rust Docker image for 卖鱼佬看图王 (Maiyulao CAD) v12.0.0
# Zero AutoCAD, zero ODAFileConverter, zero Xvfb, zero Python runtime required
# (debian:bookworm-slim + fonts-noto-cjk + <= 36 MiB stripped Rust CLI).
#
# Build:
#   docker build -t maiyulao-cad:12.0.0 .
# Usage:
#   docker run --rm -v "$PWD:/work" maiyulao-cad:12.0.0 inspect /work/drawing.dwg --json
#   docker run --rm -i -v "$PWD:/work" maiyulao-cad:12.0.0 mcp

FROM rust:1.98-slim-bookworm AS builder

WORKDIR /src
COPY README.md /src/README.md
COPY scripts/eval/agent_ab/compiler.d.ts /src/scripts/eval/agent_ab/compiler.d.ts
COPY rust/cadpeek_rs /src/rust/cadpeek_rs
COPY rust/crates /src/rust/crates

WORKDIR /src/rust/cadpeek_rs
RUN cargo build --locked --release --no-default-features --features cli --bin maiyulao-cad \
    && strip target/release/maiyulao-cad

FROM debian:bookworm-slim AS runtime

LABEL io.modelcontextprotocol.server.name="io.github.daugf2527/maiyulao-cad"

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates \
      fonts-noto-cjk \
      fontconfig \
    && fc-cache -f \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/rust/cadpeek_rs/target/release/maiyulao-cad /usr/local/bin/maiyulao-cad
RUN ln -sf /usr/local/bin/maiyulao-cad /usr/local/bin/cadpeek-rs \
    && maiyulao-cad --version \
    && maiyulao-cad doctor --json

WORKDIR /work
ENTRYPOINT ["maiyulao-cad"]
CMD ["--help"]
