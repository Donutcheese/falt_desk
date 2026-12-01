# 行波故障测距数据管理平台（轻量前端 + Rust 后端 + 历史数据库）

本仓库包含可直接运行的轻量前端源码、完整 Rust 后端服务，以及配套管理库与历史波形数据库，支持登录鉴权、故障记录查询、历史波形查看与多级告警管理。

## 目录结构

- \src/\、\public/\、\package.json\：React + TypeScript + Vite 轻量前端（根目录可直接构建或导入）
- \ust_backend/\：完整 Rust 后端 Workspace（含 \pi\、\ingest\、\lgorithms\、\waveform\、\persistence\ 等 10 个 crates）
- \data/management.sqlite\：平台管理库（含用户鉴权、区域数据库登记、审计日志）
- \data/db/platform-data.sql\：MariaDB / MySQL 历史数据库完整备份（含 \cepri_data\ 与宁夏省级行波测距库 \l_region_ce910f45785844eb8ad9\，内含历史故障记录、线路拓扑、参数与完整波形采样数据）

## 默认演示账号

- 用户名：\dmin\
- 密码：\
ari\

## 本地快速启动

### 1. 构建前端
\\\ash
npm install
npm run build
\\\

### 2. 导入历史数据库（MariaDB / MySQL，用于查看完整历史故障与波形）
\\\ash
mariadb -u root -p < data/db/platform-data.sql
\\\

### 3. 启动 Rust 后端 API
\\\ash
cd rust_backend
# 指定管理库与前端构建产物目录
# Linux / macOS:
FAULT_PLATFORM_DB=../data/management.sqlite FAULT_PLATFORM_WEB_DIR=../dist FAULT_PLATFORM_API_HOST=127.0.0.1 FAULT_PLATFORM_API_PORT=18443 cargo run -p api -- serve

# Windows PowerShell:
$env:FAULT_PLATFORM_DB="../data/management.sqlite"
$env:FAULT_PLATFORM_WEB_DIR="../dist"
$env:FAULT_PLATFORM_API_HOST="127.0.0.1"
$env:FAULT_PLATFORM_API_PORT="18443"
cargo run -p api -- serve
\\\

启动后访问 \http://127.0.0.1:18443\，使用 \dmin\ / \
ari\ 登录即可。
