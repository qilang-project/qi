# Qi CI/CD 与容器部署指南

## 1. GitHub Actions（`setup-qi`）

仓库内置复合 Action：[`.github/actions/setup-qi/action.yml`](../.github/actions/setup-qi/action.yml)，支持 Linux / macOS / Windows 一键安装 `qi` 并自动缓存 `~/.qi` 包目录。

示例工作流（`.github/workflows/ci.yml`）：

```yaml
name: Qi CI

on: [push, pull_request]

jobs:
  check-and-test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: qilang-project/qi/.github/actions/setup-qi@main
        with:
          version: latest

      - name: 语法与类型检查
        run: qi check 主程序.qi

      - name: 单元测试
        run: qi test .

      - name: 静态环检测 + 泄漏诊断（CI 卡关）
        run: |
          qi doctor 主程序.qi --查漏 --json > doctor.json
          cat doctor.json

      - name: 生成文档与发布原生产物
        run: |
          qi doc . -o docs/API.md --仅公开
          qi -O maximum --无调试信息 compile 主程序.qi -o dist/app-linux-x64
```

## 2. 极简多阶段 Docker 镜像

模板位置：[`docker/Dockerfile.template`](../docker/Dockerfile.template)。

```bash
# 构建极简运行镜像（非 root 运行，含 CA 证书与时区）
docker build -f docker/Dockerfile.template --build-arg ENTRY=主程序.qi -t my-qi-app .

# 启动并零侵入挂载 /debug/qi 诊断端口（仅监听容器本地回环）
docker run -d --name my-qi-app -p 43910:43910 \
  -e QI_DEBUG_ADDR=127.0.0.1:46060 \
  my-qi-app

# 进容器用 qi top 或 curl 查看实时 CPU% / 堆增量 / 协程转储
docker exec my-qi-app curl -s http://127.0.0.1:46060/debug/qi/stats
```

## 3. macOS 零 Docker 交叉编译 Linux

若直接部署到 Linux VM（x86_64 / arm64 / 龙芯 loongarch64），无需 Docker，装好 [`zig`](https://ziglang.org/download/) 后一行产出静态链接运行时的原生 ELF。首次编译会自动下载对应的 Linux 运行时（约 110 MB，只需一次；龙芯版需自己构建）：

```bash
qi --target linux --arch x86_64 --release-runtime -O maximum --无调试信息 compile 主程序.qi -o app-linux
qi --target linux --arch aarch64 --release-runtime -O maximum --无调试信息 compile 主程序.qi -o app-arm64
```
