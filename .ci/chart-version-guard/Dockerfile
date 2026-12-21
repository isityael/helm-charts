FROM dhi.io/rust:1.100.1-debian13-dev AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
RUN ["cargo", "build", "--release", "--locked", "--bin", "chart-version-guard", "-j", "2"]

FROM dhi.io/rust:1.100.1-debian13-dev
COPY --from=build /src/target/release/chart-version-guard /usr/local/bin/chart-version-guard
