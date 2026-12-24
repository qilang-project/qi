# Code Signing Policy / 代码签名策略

> Official Windows release binaries and installers for **Qi (`qilang-project/qi`)** are built exclusively on GitHub-hosted Actions runners from public source code and prepared for code signing via [SignPath.io](https://signpath.io/) (SignPath Foundation) / Authenticode. Official macOS release binaries and `.pkg` installers are signed and notarized with Apple Developer ID.

## 1. Overview / 概述

To verify binary provenance and prevent tampering, official release packages of **Qi** are digitally signed in CI/CD:

- **Windows**: `qi.exe`, `奇.exe`, `qi-<version>-windows-x64.zip`, and `qi-windows-x64.msi`
- **macOS**: `qi`, `qipkg`, bundled runtime `.dylib` libraries, and `qi-macos-arm64.pkg`

Private signing keys are never stored in this repository or on maintainer workstations in plaintext; Windows signing is handled via HSM/cloud signing (SignPath.io / Azure Artifact Signing / SSL.com eSigner) and macOS signing runs in ephemeral CI keychains.

## 2. Build Provenance / 构建来源

1. All official release binaries are compiled and packaged automatically by GitHub-hosted runners defined in [`.github/workflows/release.yml`](.github/workflows/release.yml).
2. No manually built local binaries are submitted for official release signing.
3. Unsigned build outputs are uploaded as GitHub Actions workflow artifacts and verified for origin before signing.

## 3. Team Roles / 团队角色

- **Maintainers / Committers / Reviewers**: `@liliang-cn` (GitHub organization owner of `qilang-project`)
- **Signing Approvers**: `@liliang-cn`
- Multi-Factor Authentication (MFA) is enforced on all maintainer GitHub accounts.

## 4. Privacy Policy / 隐私说明

The Qi compiler (`qi` / `奇`) and its runtime archives do not collect or transmit telemetry, analytics, or personal data. Network operations occur only when explicitly invoked by the user (e.g., `qi pkg` package commands or user-written Qi programs calling HTTP/gRPC/LLM standard libraries).

## 5. Verification / 签名验证

**Windows (PowerShell):**
```powershell
Get-AuthenticodeSignature .\qi-windows-x64.msi | Format-List Status, SignerCertificate
Get-AuthenticodeSignature "C:\Program Files\Qi\bin\qi.exe" | Format-List Status, SignerCertificate
```

**macOS:**
```bash
pkgutil --check-signature qi-macos-arm64.pkg
codesign -dvv /usr/local/bin/qi
```

## 6. Security Contact / 安全反馈

If you discover a compromised binary, invalid signature, or security issue, please report it via GitHub Issues or Security Advisories at <https://github.com/qilang-project/qi/security>.
