# syntax=docker/dockerfile:1
# User should build from parent directory

FROM lukemathwalker/cargo-chef:latest-rust-1.94@sha256:d5a1cca12f21de999e5b221b5c6ff5635080f4b8d5e58053241ff169e0fc60f6 AS chef

WORKDIR /app

FROM chef as builder
ARG PROFILE="release"
COPY . .
WORKDIR /app/admin_frontend
RUN echo "Building admin_frontend with profile: ${PROFILE}"
RUN if [ "$PROFILE" = "release" ]; then \
      cargo build --locked --release --bin admin_frontend; \
    else \
      cargo build --locked --bin admin_frontend; \
    fi

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS runtime
WORKDIR /app
RUN apt-get update -y \
  && apt-get install -y --no-install-recommends libc6 libssl-dev \
  # Clean up
  && apt-get autoremove -y \
  && apt-get clean -y \
  && rm -rf /var/lib/apt/lists/*

# Copy the binary from the appropriate target directory
ARG PROFILE="release"
RUN echo "Using admin_frontend with profile: ${PROFILE}"
RUN if [ "$PROFILE" = "release" ]; then \
      echo "Using release admin_frontend binary"; \
    else \
      echo "Using debug admin_frontend binary"; \
    fi
COPY --from=builder /app/target/$PROFILE/admin_frontend /usr/local/bin/admin_frontend
COPY --from=builder /app/admin_frontend/assets /app/assets
ENV RUST_BACKTRACE 1
ENV RUST_LOG info

ARG ADMIN_FRONTEND_PORT
ARG PORT
ENV PORT=${ADMIN_FRONTEND_PORT:-${PORT:-3000}}
EXPOSE $PORT

CMD ["admin_frontend"]
