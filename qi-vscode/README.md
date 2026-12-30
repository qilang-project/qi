# Qi Language VSCode Extension

Qi 编程语言的 Visual Studio Code 扩展，提供语法高亮、代码片段和语言服务器集成。

## 功能特性

### 🎨 语法高亮
- **Qi v3 中文关键字支持**: 完整支持 `遍历 ... 取 ...`、`只要`、`循环`、`选择`、`类型 别名 = 原类型`、`实现` / `为 ... 实现 ...`、`成功`/`失败`/`有`/`没有` 与 `自身`
- **类型系统高亮**: 区分基本类型、集合类型、类型别名和自定义类型
- **函数与原生 SVO 方法**: 高亮函数声明、调用及原生数组/字典/字符串规范方法（如 `.归约`、`.映射`、`.过滤`、`.开头是`、`.结尾是`、`.切分`）
- **注释和嵌套插值字符串**: 支持单行/嵌套多行注释、原始反引号串以及可嵌套的 `${...}` / `￥{...}` 字符串插值
- **数字、操作符与 LiveView 模板**: 区分不同数字进制、管道/匹配运算符以及 `HTML { ... }` 内嵌模板（`如果`/`遍历`/`键`）

### 🧩 代码片段
- **常用代码模板**: 快速插入函数、循环、条件语句等
- **中文触发词**: 使用中文关键字触发代码片段
- **智能占位符**: 支持变量名和类型的快速替换

### 🔧 语言服务器集成
- **自动发现**: 自动查找系统中的 qi-lsp 可执行文件
- **智能补全**: 代码补全和参数提示
- **语义诊断**: 实时错误检查和类型验证
- **跳转定义**: 快速跳转到符号定义
- **查找引用**: 查找符号的所有引用

### 🎭 主题支持
- **Qi Dark**: 专为 Qi 语言设计的深色主题
- **Qi Light**: 专为 Qi 语言设计的浅色主题
- **中文优化**: 针对中文字符优化的颜色方案

### 🐛 F5 一键断点调试（LLDB + 中文符号）
- **开箱即用**：内置 `type: "qi"` 调试配置，按 `F5` 自动以 `-O none -d`（完整 DWARF）编译当前 `.qi` 文件并启动 CodeLLDB（未安装时使用 `qi dap`）；`"request": "attach"` 附加到进程。
- **Qi LLDB 格式化脚本（`debugger/qi_lldb.py`）**：直接显示数组、字典、枚举、选项与字符串内容；中文调试命令——`qi-bt`（自动把 `_Z_<HEX>` 还原为中文 `包名.函数名`）、`qi-var`（`谁.标签[1]`、`表["二"]`）、`qi-demangle`、`qi-str`（查看 RC 字符串内容与引用计数）、`qi-arr`（查看数组长度与元素）、`qi-obj`（查看 RC 对象头）。
- **联动剖析**：在 `launch.json` 中可直接打开 `memoryProfile: true`、`cpuProfile: true` 或 `debugAddr: "127.0.0.1:46060"` 同步采集内存/CPU 与 `/debug/qi` 诊断面板。

## 安装

### 从 VSCode Marketplace 安装
1. 打开 VSCode
2. 按 `Ctrl+Shift+X` (Windows/Linux) 或 `Cmd+Shift+X` (macOS) 打开扩展面板
3. 搜索 "Qi Language"
4. 点击安装

### 手动安装
1. 下载 `.vsix` 文件
2. 在 VSCode 中按 `Ctrl+Shift+P` (Windows/Linux) 或 `Cmd+Shift+P` (macOS)
3. 输入 "Extensions: Install from VSIX"
4. 选择下载的 `.vsix` 文件

## 配置

### 语言服务器设置
在 VSCode 设置中搜索 "Qi Language" 来配置以下选项：

```json
{
  "qi.languageServer.enabled": true,        // 启用语言服务器
  "qi.languageServer.path": "",             // 语言服务器路径（留空自动查找）
  "qi.languageServer.debug": false,          // 启用调试模式
  "qi.formatting.enabled": true,             // 启用代码格式化
  "qi.formatting.indentSize": 4,             // 格式化缩进大小
  "qi.completion.enabled": true,             // 启用代码补全
  "qi.diagnostics.enabled": true             // 启用语义诊断
}
```

### 代码片段
支持以下代码片段（使用中文触发词）：

| 触发词 | 描述 |
|--------|------|
| `包` | 包声明 |
| `函数` | 函数声明 |
| `异步函数` | 异步函数声明 |
| `实现` | 类型实现块（`实现 类型 { ... }`） |
| `为实现` | 特性实现块（`为 类型 实现 特性 { ... }`） |
| `变量` | 变量声明 |
| `类型` | 类型别名声明（`类型 别名 = 原类型`） |
| `如果` | 条件语句 |
| `只要` | 条件循环 |
| `遍历` | 集合/范围遍历（`遍历 目标 取 变量`） |
| `遍历解构` | 元组/键值遍历（`遍历 目标 取 (键, 值)`） |
| `循环` | 无限循环 |
| `选择` | 通道多路选择（`选择 { 变量 x = <-ch => ..., 超时(...) => ..., 默认 => ... }`） |
| `匹配结果` | 结果枚举匹配（`成功` / `失败`） |
| `匹配选项` | 选项枚举匹配（`有` / `没有`） |
| `返回` | 返回语句 |
| `结构体` | 结构体声明 |
| `枚举` | 枚举声明 |
| `导入` | 导入语句 |
| `打印行` | 打印一行 |
| `等待` | 等待表达式 |

### 主题设置
1. 按 `Ctrl+Shift+P` (Windows/Linux) 或 `Cmd+Shift+P` (macOS)
2. 输入 "Preferences: Color Theme"
3. 选择 "Qi Dark" 或 "Qi Light"

## 开发

### 环境要求
- Node.js 18.x 或更高版本
- npm 或 yarn
- Visual Studio Code

### 安装依赖
```bash
npm install
```

### 编译
```bash
npm run compile
```

### 测试
```bash
npm test
```

### 代码检查
```bash
npm run lint
```

### 打包
```bash
npm run package
```

### 调试
1. 按 `F5` 启动调试会话
2. 在新的 VSCode 窗口中打开 `.qi` 文件测试扩展

### 项目结构
```
qi-vscode/
├── src/                    # 源代码
│   └── extension.ts       # 主扩展文件
├── syntaxes/               # 语法文件
│   └── qi.tmLanguage.json # TextMate 语法
├── snippets/               # 代码片段
│   └── qi.code-snippets   # Qi 代码片段
├── themes/                 # 主题文件
│   ├── qi-dark.json      # 深色主题
│   └── qi-light.json     # 浅色主题
├── test/                   # 测试文件
├── package.json           # 扩展清单
├── tsconfig.json          # TypeScript 配置
└── README.md             # 说明文档
```

## 语言服务器集成

扩展会自动查找系统中的 `qi-lsp` 可执行文件，搜索路径包括：
- 系统 PATH
- `~/.local/bin`
- `~/.cargo/bin`
- `/usr/local/bin` (macOS/Linux)
- `/opt/homebrew/bin` (macOS Apple Silicon)

### 自定义语言服务器路径
如果自动查找失败，可以在设置中指定路径：

```json
{
  "qi.languageServer.path": "/path/to/qi-lsp"
}
```

## 故障排除

### 语言服务器未启动
1. 确认已安装 `qi-lsp`
2. 检查设置中的语言服务器路径
3. 查看输出面板的 "Qi Language Server" 频道

### 语法高亮不工作
1. 确认文件扩展名为 `.qi`
2. 检查 VSCode 右下角的语言模式是否显示为 "Qi"
3. 尝试重新加载窗口 (`Ctrl+R` 或 `Cmd+R`)

### 代码片段不工作
1. 确认已启用扩展
2. 检查是否在其他语言的文件中尝试使用 Qi 片段
3. 尝试重启 VSCode

## 贡献

欢迎贡献代码！请遵循以下步骤：

1. Fork 本仓库
2. 创建功能分支 (`git checkout -b feature/amazing-feature`)
3. 提交更改 (`git commit -m 'Add some amazing feature'`)
4. 推送到分支 (`git push origin feature/amazing-feature`)
5. 创建 Pull Request

## 许可证

[MITNC-1.0 (MIT + NO CLAUDE License)](LICENSE) - 详见 [LICENSE](LICENSE) 文件

## 相关链接

- [Qi 语言官网](https://qilang.org)
- [Qi 仓库（编译器 / LSP / 编辑器扩展）](https://github.com/qilang-project/qi)
- [VSCode 扩展开发指南](https://code.visualstudio.com/api)

## 更新日志

### v0.1.0
- 初始版本发布
- 基础语法高亮支持
- 代码片段支持
- 语言服务器集成
- Qi 主题支持