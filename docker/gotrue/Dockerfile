# syntax=docker/dockerfile:1
FROM golang:1.27.5-bookworm@sha256:d4287285014a0f2664e06158c254c19ac707abbdc2120e66cf6a5b6b6d29ed8f AS base
WORKDIR /go/src/supabase
RUN git clone https://github.com/AppFlowy-IO/auth.git --depth 1 --branch 0.8.0
WORKDIR /go/src/supabase/auth
RUN test "$(git rev-parse HEAD)" = "43770901225d5fb6d2a262e62412e1c223ffd85c"
COPY wiki-owner.patch /tmp/wiki-owner.patch
RUN git apply /tmp/wiki-owner.patch
RUN CGO_ENABLED=0 go test ./internal/wikiowner && CGO_ENABLED=0 go build -o /auth .

FROM alpine:3.20
RUN adduser -D -u 1000 supabase

RUN apk add --no-cache ca-certificates curl
USER supabase

COPY --from=base /auth .
COPY --from=base /go/src/supabase/auth/migrations ./migrations

COPY start.sh .
CMD ["./start.sh"]
