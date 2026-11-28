# syntax=docker/dockerfile:1

# The game files (~5-10 GB) already live in the upstream image. We only add
# labels so ServerBox can recognise its own servers; no game code is copied.
ARG BASE_IMAGE=left4devops/l4d2:latest
FROM ${BASE_IMAGE}

LABEL org.opencontainers.image.title="L4D2 ServerBox Server"
LABEL org.opencontainers.image.source="https://github.com/NexPG/L4D2-ServerBox"
LABEL org.opencontainers.image.licenses="GPL-3.0-only"
