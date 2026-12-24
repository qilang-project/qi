# 发布包代码签名与公证配置（macOS & Windows）

`qi/.github/workflows/release.yml` 已内置 macOS Developer ID 签名公证与 Windows Authenticode 签名步骤。所有步骤均按 **GitHub Repository Secrets 是否配置** 自动启用；未配置时静默跳过，不影响日常构建。

---

## 一、macOS：Developer ID 签名 + Apple 公证（Gatekeeper 免拦截）

### 1. 准备两张证书（Apple Developer Portal → Certificates）
1. **Developer ID Application**（签 `qi`、`qipkg` 与捆绑的 `.dylib`，开启 Hardened Runtime）
2. **Developer ID Installer**（签 `qi-macos-arm64.pkg`）

在 Mac「钥匙串访问」中将两张证书连同私钥分别导出为 `app.p12` 和 `installer.p12`（记下导出密码），然后写入 `qilang-project/qi` 仓库 Secrets：

```bash
base64 -i app.p12 | gh secret set APPLE_DEV_ID_APP_P12 -R qilang-project/qi
gh secret set APPLE_DEV_ID_APP_PASSWORD -R qilang-project/qi

base64 -i installer.p12 | gh secret set APPLE_DEV_ID_INSTALLER_P12 -R qilang-project/qi
gh secret set APPLE_DEV_ID_INSTALLER_PASSWORD -R qilang-project/qi
```

### 2. 配置公证凭据（二选一）

**方式 A（推荐）：App Store Connect API Key（免 2FA，不过期）**
在 App Store Connect → 用户和访问 → 密钥 中生成 `.p8` 密钥：
```bash
base64 -i AuthKey_XXXXXXXXXX.p8 | gh secret set APPLE_ASC_KEY_P8 -R qilang-project/qi
gh secret set APPLE_ASC_KEY_ID -R qilang-project/qi       # 如 XXXXXXXXXX
gh secret set APPLE_ASC_ISSUER_ID -R qilang-project/qi    # UUID
```

**方式 B：Apple ID + App 专用密码**
```bash
gh secret set APPLE_ID -R qilang-project/qi               # Apple ID 邮箱
gh secret set APPLE_APP_PASSWORD -R qilang-project/qi     # appleid.apple.com 生成的 App 专用密码
gh secret set APPLE_TEAM_ID -R qilang-project/qi          # 10 位 Team ID（如 NUDL4XSA6J）
```

配置完成后，每次推 tag 发布都会自动签 `qi`/`qipkg`/`*.dylib`、签 `.pkg`、提交 `notarytool` 公证并 `stapler` 装订票据。

---

## 二、Windows：Authenticode 签名（Smart App Control / WDAC 放行）

`release.yml` 支持四种签名后端（按已配置 Secret 自动启用）：

### 方式 0：SignPath Foundation（开源项目免费）
> 申请入口：<https://signpath.org/>（审批通过后在 SignPath 控制台创建 Project `qi` 与 Signing Policy `release-signing`，Artifact Configuration 设为签发 `dist-x86_64-pc-windows-msvc` 内的 `.zip` 与 `.msi`）。

```bash
gh secret set SIGNPATH_API_TOKEN -R qilang-project/qi
gh secret set SIGNPATH_ORGANIZATION_ID -R qilang-project/qi
# 可选（默认值分别为 qi 和 release-signing）：
# gh secret set SIGNPATH_PROJECT_SLUG -R qilang-project/qi
# gh secret set SIGNPATH_POLICY_SLUG -R qilang-project/qi
```

### 方式 1：Azure Artifact Signing（微软官方，$9.99/月，Smart App Control 秒过）
> 适用于支持地区的企业/个人主体（美/加/欧/英/日/韩/新等）。

```bash
gh secret set AZURE_TENANT_ID -R qilang-project/qi
gh secret set AZURE_CLIENT_ID -R qilang-project/qi
gh secret set AZURE_CLIENT_SECRET -R qilang-project/qi
gh secret set AZURE_SIGNING_ENDPOINT -R qilang-project/qi   # 如 https://eus.codesigning.azure.net/
gh secret set AZURE_SIGNING_ACCOUNT -R qilang-project/qi
gh secret set AZURE_SIGNING_PROFILE -R qilang-project/qi
```

### 方式 2：SSL.com eSigner Cloud HSM（支持中国大陆个人/企业，无需实体 USB Key）
```bash
gh secret set ESIGNER_USERNAME -R qilang-project/qi
gh secret set ESIGNER_PASSWORD -R qilang-project/qi
gh secret set ESIGNER_CREDENTIAL_ID -R qilang-project/qi
gh secret set ESIGNER_TOTP_SECRET -R qilang-project/qi
```

### 方式 3：标准 `.pfx` 证书（`signtool.exe` + DigiCert RFC3161 时间戳）
```bash
base64 -i windows-codesign.pfx | gh secret set WINDOWS_SIGN_PFX_BASE64 -R qilang-project/qi
gh secret set WINDOWS_SIGN_PFX_PASSWORD -R qilang-project/qi
```
