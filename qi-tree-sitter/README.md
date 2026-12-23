# tree-sitter-qi

Qi（奇语）编程语言的 Tree-sitter 语法定义与高亮查询，可用于 **Neovim**、**Zed**、**Helix** 及代码托管平台语法高亮。

## 生成与测试

```bash
npm install
npx tree-sitter generate
npx tree-sitter parse ../qi/示例/基础/中文优雅语法.qi
```

## 覆盖语法
- 可选分号（ASI）与中英文标点
- `|>` / `｜》` 管道运算符与 `=>` 单表达式体
- `为 类型 实现 特性` 中文语序特性实现、`延迟`、`弱` 字段与弱捕获
- `@工具` / `@描述` / `@可选` 等编译期注解
- 字符串插值 `${...}`、原始反引号串与 LiveView `HTML { ... }` 块
