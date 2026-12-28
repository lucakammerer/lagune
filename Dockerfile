# The image with the server, and with `--target program` the program `lagune` for the computers that sync.
# image.sh builds and tries both.

# The version in rust-toolchain.toml. The file itself would only make rustup load what the gate needs.
FROM rust:1.100.1-alpine3.24@sha256:8dff9d92dbf2ec89a5f1dca2cc9f1e8fff245268023e8697a1c219c5c175f31d AS source
WORKDIR /lagune
ENV CARGO_PROFILE_RELEASE_STRIP=true
COPY . .

FROM source AS build-program
RUN cargo build --release --locked -p client

# Linked with musl, so it runs on every Linux.
FROM scratch AS program
COPY --from=build-program /lagune/target/release/lagune /

# It goes on from there, because both need many of the same libraries.
FROM build-program AS build-server
RUN cargo build --release --locked -p server && mkdir /data

# No shell and nothing else to run. Its user is 65532.
FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
LABEL org.opencontainers.image.source=https://github.com/lucakammerer/lagune
LABEL org.opencontainers.image.description="Files on your own server"
LABEL org.opencontainers.image.licenses=MIT
# The second one is there if licences.sh has made it.
COPY LICENSE THIRD_PARTY.tx[t] /licenses/
COPY --from=build-server /lagune/target/release/lagune-server /lagune-server
# A new volume takes over whose the folder is.
COPY --from=build-server --chown=65532:65532 --chmod=700 /data /data
VOLUME /data
EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=10s --start-period=60s --start-interval=1s CMD ["/lagune-server", "health", "127.0.0.1:8000"]
# As the first process of a container it would not notice any other one. It loses nothing by that.
STOPSIGNAL SIGKILL
ENTRYPOINT ["/lagune-server"]
# Every address of the container. Outside of it only this computer or a proxy gets there, see compose.yaml.
CMD ["start", "/data", "0.0.0.0:8000"]
