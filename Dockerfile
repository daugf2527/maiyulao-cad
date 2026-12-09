# Standalone / air-gapped Docker image for cadpeek v4.0
# Includes: Python 3.12 + ezdxf + PyMuPDF + Pillow + shapely + networkx + MCP/FastAPI + Xvfb + Noto CJK + ODAFileConverter

FROM python:3.12-slim

ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONUNBUFFERED=1 \
    CADPEEK_ODA_BIN=/opt/oda/ODAFileConverter \
    CADPEEK_CACHE_DIR=/cache

RUN apt-get update && apt-get install -y --no-install-recommends \
      xvfb \
      xauth \
      fonts-noto-cjk \
      fontconfig \
      libgl1 \
      libegl1 \
      libglib2.0-0 \
      libx11-6 \
      libx11-xcb1 \
      libxrender1 \
      libxi6 \
      libxrandr2 \
      libxcb1 \
      libxcb-icccm4 \
      libxcb-image0 \
      libxcb-keysyms1 \
      libxcb-randr0 \
      libxcb-render0 \
      libxcb-render-util0 \
      libxcb-shape0 \
      libxcb-shm0 \
      libxcb-sync1 \
      libxcb-xfixes0 \
      libxcb-xkb1 \
      libxcb-xinerama0 \
      libxcb-cursor0 \
      libxkbcommon0 \
      libxkbcommon-x11-0 \
      libdbus-1-3 \
    && fc-cache -f \
    && rm -rf /var/lib/apt/lists/*

# Bundle pre-verified ODAFileConverter runtime (zero internet download at build or runtime)
COPY vendor/oda /opt/oda

WORKDIR /app
COPY pyproject.toml README.md /app/
COPY src /app/src

ARG PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple
RUN PIP_INDEX_URL=${PIP_INDEX_URL} pip install --no-cache-dir "/app[server]" \
    && mkdir -p /cache \
    && cadpeek doctor

ENTRYPOINT ["cadpeek"]
CMD ["doctor"]
