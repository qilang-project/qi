---
name: qi-release
description: Release a Qi (奇语) package such as qi-harness, qi-web, qi-graph or qi-kv to both pkg.qilang.org and GitHub Releases. Use when the user asks to release, publish, tag or ship a Qi package (发布 / 发版 / 打 tag / qi 包 发布), to add release automation to a package repository, or to fix a release that reached only one of the two places. Not for releasing the Qi compiler itself.
metadata:
  author: qilang
  version: "1.0"
---

# 发布奇语包

一次发布 = 注册中心（pkg.qilang.org）+ GitHub Release，两边版本相同，缺一边就不算完成。

硬规则：
- 先推提交，等 CI 通过，再打 tag 或发布。注册中心的版本不能覆盖，也撤不回来。
- 令牌不出现在命令行明文、日志、提交里。
- `git add` 只加明确路径。
- 破坏性变更升主版本（`0.x` 升次版本），并写进迁移说明。

## 1. 准备

```bash
git fetch && git status -sb                                   # 干净，且与 origin/main 一致
curl -s https://pkg.qilang.org/api/v1/packages/<包名> | jq '.latest'
gh release list -L 3
git log --oneline <上次发布的提交>..HEAD
```

- `qi.toml` 的 `版本` 改成 `主.次.补`；`README.md`、`SKILL.md` 里写了版本的一起改。
- 核对 `最低Qi版本`：用到了更新的编译器能力就提高。
- `CHANGELOG.md`：`## [Unreleased]` 下的内容移到 `## [X.Y.Z] - 日期`。这一节就是 GitHub Release 的说明。
- `qi test 测试目录` 全部通过，用最新发布的 `qi`（CI 也用它）。

## 2. 试包

从干净导出打包，不要在工作目录里打，避免带进未提交的文件：

```bash
d=$(mktemp -d) && git archive HEAD | tar x -C "$d" && (cd "$d" && qi 包 发布 --只打包)
```

## 3. 提交并等 CI

提交信息 `release: X.Y.Z`，推到 main，用 `gh run list --branch main` 确认这个提交的 CI 是 success。

## 4. 发布

仓库有 `.github/workflows/release.yml` 时，推 tag 即可：

```bash
git tag vX.Y.Z && git push origin vX.Y.Z
gh run watch $(gh run list --workflow release.yml -L 1 --json databaseId -q '.[0].databaseId') --exit-status
```

流程核对版本、等 CI、发布到注册中心、试装、建 GitHub Release。可以重跑，已有的会跳过：
`gh workflow run release.yml -f tag=vX.Y.Z`。

没有这个文件时，按 `docs/包管理指南.md` 的「用 GitHub Actions 发布」加上；它调用 `qilang-project/qi/.github/workflows/package-release.yml`，仓库或组织需要 secret `QI_REGISTRY_TOKEN`。

### 手工发布

在第 2 步的导出目录里：

```bash
QI_REGISTRY_TOKEN="$(cat ~/.config/qpkg/key)" qi 包 发布
```

再建 GitHub Release，指向同一个提交：

```bash
gh release create vX.Y.Z --target <提交完整哈希> --title "<仓库名> vX.Y.Z" --notes-file <说明文件>
```

本机没有 `~/.config/qpkg/key` 就到有的机器上发，不要复制或打印令牌。

## 5. 核对

- 注册中心 `latest` 是新版本。
- 空目录里 `qi 包 添加 <包名> X.Y.Z`，再运行一个用到它的小程序。
- `gh release view vX.Y.Z` 存在，tag 指向发布的提交。

## 常见问题

| 现象 | 处理 |
|---|---|
| tag 与 `qi.toml` 版本不一致 | 改对版本后重新提交，删掉错的 tag 再打 |
| 注册中心已有该版本但内容不同 | 不能覆盖，升补丁号重发 |
| 只发了一边 | 重跑 `release.yml`，或手工补另一边 |
| 依赖它的包还在用旧版本 | `qi.toml` 里的依赖是精确版本，逐个升级并跑测试 |
