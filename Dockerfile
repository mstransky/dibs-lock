# Dibs server image: a static musl binary on scratch.
#
#   docker build -t dibs .
#   docker run -d --name dibs -p 7878:7878 -v dibs-data:/data dibs
#   docker exec dibs dibs ping
#
# Port 7878 is the client port. The monitoring port 9090 (/metrics, /healthz,
# /readyz, /debug/keys) is NOT published by default; add -p 127.0.0.1:9090:9090
# if you want it. Without --auth-file there is no auth: keep 7878 on a private network.

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p dibsd -p dibs-cli
RUN mkdir /data

FROM scratch
COPY --from=build /src/target/release/dibsd /dibsd
COPY --from=build /src/target/release/dibs /dibs
COPY --from=build --chown=65532:65532 /data /data
ENV PATH=/
USER 65532:65532
VOLUME /data
EXPOSE 7878
ENTRYPOINT ["/dibsd"]
CMD ["--listen", "0.0.0.0:7878", "--data", "/data", "--admin-listen", "0.0.0.0:9090"]
