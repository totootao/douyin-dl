# syntax=docker/dockerfile:1
# 多阶段构建：musl 静态编译 → scratch 空镜像，最终镜像仅含单个二进制（约 10MB）

FROM rust:1.88-alpine AS builder
RUN apk add --no-cache musl-dev gcc
WORKDIR /app

# 先复制依赖清单以利用层缓存
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
COPY static ./static

# alpine 基础镜像默认目标即 x86_64-unknown-linux-musl（默认静态链接 crt-static）
RUN cargo build --release && strip target/release/douyin-dl

FROM scratch
COPY --from=builder /app/target/release/douyin-dl /douyin-dl
ENV DATA_DIR=/data PORT=8080
EXPOSE 8080
VOLUME /data
ENTRYPOINT ["/douyin-dl"]
