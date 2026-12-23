---
name: release
description: Veloce 标准发版流程：根据上一个 tag 以来的提交生成中英文 docs/release-note/vX.Y.Z.md，同步更新 Cargo.toml / Cargo.lock / packaging/macos/Info.plist 版本号，执行 locked 测试与零警告检查，提交并推送 tag 触发 GitHub Actions 签名公证并发布安装包。当用户说“发版”、“发个版本”、“release”、“打 tag 发布”时使用。
---

# Veloce 发版流程规范

执行发版时严格按以下步骤顺序进行：

## 1. 确认目标版本号与变更范围
1. 检查当前工作区是否干净（`git status -s`）。
2. 查找上一个发布标签并查看提交记录（若尚无标签则查看最近提交）：
   ```bash
   git describe --tags --abbrev=0 2>/dev/null || true
   git log <prev_tag>..HEAD --oneline
   ```
3. 与用户确认或按语义化版本确定本次目标版本 `X.Y.Z`（Tag 为 `vX.Y.Z`）。

## 2. 生成双语 Release Note
同时创建英文默认版与中文版发行说明：
1. **英文默认版**：`docs/release-note/vX.Y.Z.md`（会被 CI 直接作为 GitHub Release 正文）
   - 标题与语言切换栏（中文链接必须使用仓库完整 blob URL，确保在 GitHub Releases 页面点击不 404）：
     ```markdown
     # Veloce vX.Y.Z

     **English** · [简体中文](https://github.com/tyuan511/veloce/blob/main/docs/release-note/vX.Y.Z.zh-CN.md)

     Release Date: YYYY-MM-DD
     ```
   - 建议分组：`## ✨ New Features`、`## ⚡ Performance`、`## 🎨 UI & UX Improvements`、`## 🐛 Bug Fixes`、`## 🔐 Security & Stability`
2. **中文版**：`docs/release-note/vX.Y.Z.zh-CN.md`
   - 标题与语言切换栏：
     ```markdown
     # Veloce vX.Y.Z

     [English](vX.Y.Z.md) · **简体中文** · [GitHub Release](https://github.com/tyuan511/veloce/releases/tag/vX.Y.Z)

     发布日期：YYYY-MM-DD
     ```
   - 建议分组：`## ✨ 新功能`、`## ⚡ 性能优化`、`## 🎨 界面与交互优化`、`## 🐛 问题修复`、`## 🔐 安全与稳定性`
- 只写有实际代码/提交支撑的内容，不编造未验证的项，确保中英文内容一一对应。

## 3. 同步版本号
同步修改以下文件中的版本号为 `X.Y.Z`：
1. 根目录 `Cargo.toml`（`[workspace.package] version = "X.Y.Z"`）
2. `Cargo.lock`（通过 `cargo check --workspace` 自动同步 `veloce`、`vfs-core`、`veloce-store`、`veloce-mount` 的版本号）
3. `packaging/macos/Info.plist`（`CFBundleShortVersionString` 与 `CFBundleVersion`，并确认 `CFBundleIdentifier` 为 `dev.fastvibe.veloce`）

## 4. 发版前本地校验
必须确保锁定依赖下零警告通过测试、Clippy 与二进制检查：
```bash
cargo test --workspace --locked && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo check --bins --locked
```

## 5. 提交、打 Tag 并推送
Commit message 遵循 `AGENTS.md`（英文 conventional commit）：
```bash
git add Cargo.toml Cargo.lock packaging/macos/Info.plist docs/release-note/vX.Y.Z.md docs/release-note/vX.Y.Z.zh-CN.md
git commit -m "release: publish Veloce vX.Y.Z"
git tag -a vX.Y.Z -m "Release Veloce vX.Y.Z"
git push origin main vX.Y.Z
```

## 6. CI 自动发布说明
推送 `vX.Y.Z` 标签后，`.github/workflows/release.yml` 会自动：
- 校验 Tag 与 `Cargo.toml` 版本一致；
- 构建 macOS arm64 与 macOS x86_64 release 二进制，打包 `Veloce.app`（`dev.fastvibe.veloce`）与 DMG，使用 Developer ID 签名并通过 App Store Connect API 公证与装订；
- 生成包含各平台文件名、大小、SHA-256 与下载地址的 `latest.json` 清单（供应用内检查更新与镜像源自动切换校验使用）；
- 读取 `docs/release-note/vX.Y.Z.md` 作为 GitHub Release 正文并上传安装包与 `latest.json`。
