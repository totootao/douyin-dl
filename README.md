# douyin-dl · 抖音下载器

基于 Rust 的抖音下载服务，提供 Web 任务管理界面，支持：

- **单视频**：粘贴分享链接（含 `v.douyin.com` 短链）下载无水印视频
- **合集**：下载整个合集全部作品
- **UP主**：下载用户主页全部作品
- **跟随更新**：合集 / UP主任务可开启"跟随更新"，**每天自动检查一次**并下载新作品
- **二维码登录**：Web 界面扫码登录抖音账号，或手动粘贴 Cookie
- **图集支持**：图文作品自动下载全部图片

技术栈：`axum + tokio + reqwest(rustls) + rusqlite`，纯 Rust 单二进制，无外部依赖。

## 快速开始（Docker，推荐）

```bash
docker run -d \
  --name douyin-dl \
  -p 8080:8080 \
  -v ./data:/data \
  tototao/douyin-dl:latest
```

打开 `http://localhost:8080` 即可使用。数据（SQLite 数据库 + 下载的视频）全部保存在 `/data` 卷中。

镜像基于 `scratch` 构建，仅包含一个静态编译的二进制文件（约 10MB）。

## 使用说明

1. **单视频**：直接粘贴链接即可，无需登录
2. **合集 / UP主**：需要登录（扫码或 Cookie）。粘贴链接 → 勾选"跟随更新" → 添加任务
3. **跟随更新**：默认每 24 小时检查一次，自动下载新发布的作品；也可随时手动点"检查更新"
4. 下载目录：`/data/downloads/{任务ID}/{作品ID}_{标题}.mp4`

## 环境变量

| 变量 | 默认值 | 说明 |
|---|---|---|
| `PORT` | `8080` | Web 端口 |
| `DATA_DIR` | `/data` | 数据目录（数据库 + 下载文件） |
| `CHECK_INTERVAL_HOURS` | `24` | 跟随更新检查间隔（小时） |
| `CONCURRENCY` | `2` | 同时下载数（1-8） |
| `MAX_ITEMS` | `2000` | 每个 UP主/合集最多拉取的作品数 |

## 登录说明

- **扫码登录**：点击右上角"未登录" → 生成二维码 → 抖音 App 扫码确认
- **Cookie 登录**：浏览器登录 douyin.com 后，F12 → 网络 → 复制任意请求的 Cookie 请求头，粘贴保存

> 抖音风控持续变化：作品列表接口需要有效登录 Cookie（服务端已实现 a_bogus 签名）；单视频下载无需登录即可使用。

## 从源码构建

```bash
cargo build --release
DATA_DIR=./data ./target/release/douyin-dl
```

## API 摘要

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/tasks` | 任务列表 |
| POST | `/api/tasks` | 添加任务 `{url, auto_follow}` |
| GET | `/api/tasks/{id}/items` | 作品列表 |
| POST | `/api/tasks/{id}/refresh?full=1` | 检查更新 / 完整重扫 |
| POST | `/api/tasks/{id}/retry` | 重试失败作品 |
| POST | `/api/login/qr` | 生成登录二维码 |
| GET | `/api/login/qr/poll` | 轮询扫码状态 |
| POST | `/api/login/cookie` | 粘贴 Cookie 登录 |

## CI/CD

仓库包含 `.github/workflows/docker.yml`：推送到 `main` 或手动触发（workflow_dispatch）时自动构建并推送镜像到 `tototao/douyin-dl`。

需要在仓库 Secrets 中配置：

| Secret | 说明 |
|---|---|
| `DOCKERHUB_USERNAME` | Docker Hub 用户名 |
| `DOCKERHUB_TOKEN` | Docker Hub **Access Token**（Account Settings → Security → New Access Token，权限 Read & Write） |

> 说明：Docker Hub 对 GitHub Actions 等 CI 的共享出口 IP 限制了账号密码推送（实测同凭据本地可推、CI 内 401）。因此：
> - 配置了 Access Token 时，CI 全自动构建并推送；
> - 未配置（或仅账号密码）时，CI 自动降级为**仅构建验证**，镜像由发布环境直接通过 registry API 推送（本次发布的 `latest` / `v1.0.0` 即由此方式推送，压缩后仅 2.29 MB）。

## 免责声明

仅供个人学习与研究使用，请尊重创作者权益，下载内容请勿用于商业用途。本项目与抖音官方无关。
