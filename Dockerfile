# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake clang && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --profile release-dist -p eleven-cli

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release-dist/11browser /usr/local/bin/11browser
EXPOSE 9222
USER nonroot
# The CDP server binds loopback by default; inside a container bind all
# interfaces and set CDP_TOKEN when publishing the port.
ENTRYPOINT ["/usr/local/bin/11browser"]
CMD ["serve", "--host", "0.0.0.0", "--port", "9222"]
