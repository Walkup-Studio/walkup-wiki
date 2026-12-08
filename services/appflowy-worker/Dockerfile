# syntax=docker/dockerfile:1
FROM lukemathwalker/cargo-chef:latest-rust-1.94@sha256:d5a1cca12f21de999e5b221b5c6ff5635080f4b8d5e58053241ff169e0fc60f6 AS chef

# Set the initial working directory
WORKDIR /app
RUN apt update && apt install lld clang -y

FROM chef as planner
COPY . .

# Compute a lock-like file for our project
RUN cargo chef prepare --recipe-path recipe.json

FROM chef as builder

# Update package lists and install protobuf-compiler along with other build dependencies
RUN apt update && apt install -y protobuf-compiler lld clang

ARG PROFILE="release"

COPY --from=planner /app/recipe.json recipe.json
# Cargo Chef omits the registry override from its workspace skeleton.
COPY vendor/cookie-0.16.2 /app/vendor/cookie-0.16.2
# Build our project dependencies with optimized settings
ENV CARGO_BUILD_JOBS=4
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true
ENV CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse
RUN echo "Building worker with profile: ${PROFILE} "
RUN if [ "$PROFILE" = "release" ]; then \
      cargo chef cook --release --recipe-path recipe.json; \
    else \
      cargo chef cook --recipe-path recipe.json; \
    fi

COPY . .

WORKDIR /app/services/appflowy-worker
RUN if [ "$PROFILE" = "release" ]; then \
      cargo build --locked --release --bin appflowy_worker; \
    else \
      cargo build --locked --bin appflowy_worker; \
    fi

# Match the Debian release used by the Rust builder for libc and OpenSSL.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS runtime
WORKDIR /app/services/appflowy-worker
RUN apt-get update -y \
    && apt-get install -y --no-install-recommends openssl \
    && apt-get install -y -y ca-certificates \
    # Clean up
    && apt-get autoremove -y \
    && apt-get clean -y \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app/
# Copy the binary from the appropriate target directory
ARG PROFILE="release"
RUN echo "Building worker with profile: ${PROFILE} "
RUN if [ "$PROFILE" = "release" ]; then \
      echo "Using release worker binary"; \
    else \
      echo "Using debug worker binary"; \
    fi
COPY --from=builder /app/target/$PROFILE/appflowy_worker /usr/local/bin/appflowy_worker
RUN status=0; \
    output="$(LC_ALL=C ldd /usr/local/bin/appflowy_worker 2>&1)" || status=$?; \
    printf '%s\n' "$output"; \
    test "$status" -eq 0 && ! printf '%s\n' "$output" | grep -Fq 'not found'
ENV APP_ENVIRONMENT production
ENV RUST_BACKTRACE  1
CMD ["appflowy_worker"]
