# The server with made-up files. image.sh builds and tries it.

# The version in rust-toolchain.toml. The file itself would only make rustup load what the gate needs.
FROM rust:1.100.1-alpine3.24@sha256:8dff9d92dbf2ec89a5f1dca2cc9f1e8fff245268023e8697a1c219c5c175f31d AS build
WORKDIR /lagune
COPY . .
RUN CARGO_PROFILE_RELEASE_STRIP=true cargo build --release --locked -p server && mkdir /data

# No shell and nothing else to run. Its user is 65532.
FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
COPY --from=build /lagune/target/release/lagune-server /lagune-server
COPY demo /demo
# A new volume takes over whose the folder is.
COPY --from=build --chown=65532:65532 --chmod=700 /data /data
VOLUME /data
EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=10s --start-period=60s --start-interval=1s CMD ["/lagune-server", "health", "127.0.0.1:8000"]
# As the first process of a container it would not notice any other one. It loses nothing by that.
STOPSIGNAL SIGKILL
ENTRYPOINT ["/lagune-server"]
# Every address of the container. Outside of it only the proxy gets there, see compose.yaml.
CMD ["demo", "/data", "0.0.0.0:8000", "/demo"]
