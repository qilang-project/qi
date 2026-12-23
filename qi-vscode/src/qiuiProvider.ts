import * as vscode from 'vscode';
import * as fs from 'fs';
import * as path from 'path';
import { QiuiWorkspaceIndex, type SymbolLocation } from './qiuiIndex';

function toVscodeLocation(loc: SymbolLocation): vscode.Location {
    const uri = vscode.Uri.file(loc.filePath);
    const start = new vscode.Position(loc.line, loc.col);
    const end = new vscode.Position(loc.line, Math.max(loc.col, loc.endCol));
    return new vscode.Location(uri, new vscode.Range(start, end));
}

function toKebab(camel: string): string {
    return camel.replace(/([a-z0-9])([A-Z])/g, '$1-$2').toLowerCase();
}

export function registerQiuiProviders(context: vscode.ExtensionContext): vscode.Disposable {
    const dtsPath = path.join(context.extensionPath, 'types', 'qiui.d.ts');
    const index = new QiuiWorkspaceIndex(dtsPath);

    // 初始扫描当前工作区中的 JS/TS 文件（异步延后避免阻塞扩展激活）
    const folders = vscode.workspace.workspaceFolders || [];
    for (const folder of folders) {
        index.scanWorkspace(folder.uri.fsPath);
    }

    const watcher = vscode.workspace.createFileSystemWatcher('**/*.{js,mjs,ts}');
    watcher.onDidCreate((uri) => index.indexFileFromDisk(uri.fsPath));
    watcher.onDidChange((uri) => index.indexFileFromDisk(uri.fsPath));
    watcher.onDidDelete((uri) => index.removeFile(uri.fsPath));

    const onDidChangeDoc = vscode.workspace.onDidChangeTextDocument((ev) => {
        const lang = ev.document.languageId;
        if (lang === 'javascript' || lang === 'typescript') {
            index.indexFile(ev.document.uri.fsPath, ev.document.getText());
        }
    });

    const onDidSaveDoc = vscode.workspace.onDidSaveTextDocument((doc) => {
        const lang = doc.languageId;
        if (lang === 'javascript' || lang === 'typescript') {
            index.indexFile(doc.uri.fsPath, doc.getText());
        }
    });

    // 1. HTML Definition Provider: <qi-*>, :prop, q-scope, q-component, @click="fn()", q-text="...", src="/static/..."
    const htmlDefProvider = vscode.languages.registerDefinitionProvider(
        { language: 'html', scheme: 'file' },
        {
            provideDefinition(document, position) {
                const res = index.resolveHtmlDefinition(
                    document.uri.fsPath,
                    document.getText(),
                    position.line,
                    position.character,
                );
                if (!res) return null;
                return toVscodeLocation(res.location);
            },
        },
    );

    // 2. HTML Hover Provider: 自定义 <qi-*> 组件说明、:prop 提示、作用域方法与状态签名
    const htmlHoverProvider = vscode.languages.registerHoverProvider(
        { language: 'html', scheme: 'file' },
        {
            provideHover(document, position) {
                const res = index.resolveHtmlHover(
                    document.uri.fsPath,
                    document.getText(),
                    position.line,
                    position.character,
                );
                if (!res) return null;
                const md = new vscode.MarkdownString(res.markdown);
                md.isTrusted = true;
                const range = new vscode.Range(
                    new vscode.Position(position.line, res.hit.startCol),
                    new vscode.Position(position.line, res.hit.endCol),
                );
                return new vscode.Hover(md, range);
            },
        },
    );

    // 3. HTML Completion Provider: 项目内 Qi.define(...) 自定义组件标签、:props 与作用域成员补全
    const htmlCompletionProvider = vscode.languages.registerCompletionItemProvider(
        { language: 'html', scheme: 'file' },
        {
            provideCompletionItems(document, position) {
                const lineText = document.lineAt(position.line).text;
                const beforeCursor = lineText.slice(0, position.character);
                const items: vscode.CompletionItem[] = [];

                // 3a. 输入 `<qi-` 或 `<` 时补全项目内 `Qi.define(...)` 定义的自定义组件
                if (/<[a-zA-Z0-9-]*$/.test(beforeCursor)) {
                    for (const comp of index.listComponents()) {
                        if (comp.kind !== 'custom-element') continue;
                        const item = new vscode.CompletionItem(comp.tagName, vscode.CompletionItemKind.Class);
                        item.detail = `QiUI 自定义组件 (${path.basename(comp.location.filePath)})`;
                        if (comp.doc) item.documentation = new vscode.MarkdownString(comp.doc);
                        const propSnippets = [...comp.props.keys()]
                            .slice(0, 4)
                            .map((p, idx) => `:${toKebab(p)}="\${${idx + 1}}"`)
                            .join(' ');
                        item.insertText = new vscode.SnippetString(
                            propSnippets ? `${comp.tagName} ${propSnippets}></${comp.tagName}>` : `${comp.tagName}></${comp.tagName}>`,
                        );
                        items.push(item);
                    }
                    return items;
                }

                // 3b. 在自定义组件标签内输入 `:` 补全组件检测到的 props
                const tagOpenMatch = beforeCursor.match(/<([a-z][a-z0-9]*-[a-z0-9-]*)\b[^>]*\s:([a-zA-Z0-9-]*)$/);
                if (tagOpenMatch) {
                    const comp = index.findComponent(tagOpenMatch[1]);
                    if (comp) {
                        for (const propName of comp.props.keys()) {
                            const kebab = toKebab(propName);
                            const item = new vscode.CompletionItem(`:${kebab}`, vscode.CompletionItemKind.Property);
                            item.detail = `<${comp.tagName}> prop (${propName})`;
                            item.insertText = new vscode.SnippetString(`${kebab}="$1"`);
                            items.push(item);
                        }
                        return items;
                    }
                }

                // 3c. 在指令表达式内部补全当前作用域的状态和方法
                const exprAttrMatch = beforeCursor.match(/(?:@|:|q-text|q-html|q-show|q-if|q-model|q-for|q-key)[^=\s]*=["'][^"']*$/);
                if (exprAttrMatch) {
                    const textBefore = document.getText(new vscode.Range(new vscode.Position(0, 0), position));
                    const scopeMatches = [...textBefore.matchAll(/\bq-scope\s*=\s*["']([A-Za-z_$][\w$-]*)["']/g)];
                    const scopeName = scopeMatches.length > 0 ? scopeMatches[scopeMatches.length - 1][1] : null;
                    const members = index.getScopeMembers(scopeName);
                    for (const member of members.values()) {
                        const kind = member.kind === 'method'
                            ? vscode.CompletionItemKind.Method
                            : vscode.CompletionItemKind.Field;
                        const item = new vscode.CompletionItem(member.name, kind);
                        item.detail = member.signature;
                        if (member.doc) item.documentation = new vscode.MarkdownString(member.doc);
                        items.push(item);
                    }
                    return items;
                }

                return items;
            },
        },
        '<', '-', ':', '@', '"', "'",
    );

    // 4. JS/TS Definition + Hover Provider: 即使无 jsconfig.json 也能跳转到 QiUI API 类型定义并看中文文档
    const jsSelector: vscode.DocumentSelector = [
        { language: 'javascript', scheme: 'file' },
        { language: 'typescript', scheme: 'file' },
    ];

    const jsDefProvider = vscode.languages.registerDefinitionProvider(jsSelector, {
        provideDefinition(document, position) {
            const res = index.resolveJsApi(
                document.uri.fsPath,
                document.getText(),
                position.line,
                position.character,
            );
            if (!res) return null;
            return toVscodeLocation(res.entry.location);
        },
    });

    const jsHoverProvider = vscode.languages.registerHoverProvider(jsSelector, {
        provideHover(document, position) {
            const res = index.resolveJsApi(
                document.uri.fsPath,
                document.getText(),
                position.line,
                position.character,
            );
            if (!res) return null;
            const md = new vscode.MarkdownString(
                ['```ts\n' + res.entry.signature + '\n```', res.entry.doc, '*QiUI 框架 API (`qiui.d.ts`)*']
                    .filter(Boolean)
                    .join('\n\n'),
            );
            md.isTrusted = true;
            const range = new vscode.Range(
                new vscode.Position(position.line, res.hit.startCol),
                new vscode.Position(position.line, res.hit.endCol),
            );
            return new vscode.Hover(md, range);
        },
    });

    // 5. 命令：为当前项目一键初始化 QiUI 类型声明（复制 qiui.d.ts 到 .qi/ 并生成 jsconfig.json）
    const setupTypesCmd = vscode.commands.registerCommand('qi.setupQiuiTypes', async () => {
        const folder = vscode.workspace.workspaceFolders?.[0];
        if (!folder) {
            vscode.window.showWarningMessage('请先打开一个 Qi 项目目录');
            return;
        }
        const root = folder.uri.fsPath;
        const targetTypesDir = path.join(root, '.qi');
        const targetDts = path.join(targetTypesDir, 'qiui.d.ts');
        fs.mkdirSync(targetTypesDir, { recursive: true });
        if (fs.existsSync(dtsPath)) {
            fs.copyFileSync(dtsPath, targetDts);
        }
        const jsconfigPath = path.join(root, 'jsconfig.json');
        if (!fs.existsSync(jsconfigPath)) {
            const cfg = {
                compilerOptions: {
                    target: 'ES2020',
                    module: 'ESNext',
                    moduleResolution: 'bundler',
                    checkJs: false,
                },
                include: ['.qi/qiui.d.ts', 'web/**/*', 'static/**/*'],
            };
            fs.writeFileSync(jsconfigPath, JSON.stringify(cfg, null, 2) + '\n', 'utf8');
        }
        vscode.window.showInformationMessage('已配置 QiUI 类型支持（.qi/qiui.d.ts + jsconfig.json）');
    });

    return vscode.Disposable.from(
        watcher,
        onDidChangeDoc,
        onDidSaveDoc,
        htmlDefProvider,
        htmlHoverProvider,
        htmlCompletionProvider,
        jsDefProvider,
        jsHoverProvider,
        setupTypesCmd,
    );
}
