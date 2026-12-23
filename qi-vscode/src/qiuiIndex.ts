import * as fs from 'fs';
import * as path from 'path';

export interface SymbolLocation {
    filePath: string;
    line: number; // 0-based
    col: number;  // 0-based
    endCol: number;
}

export interface ComponentDef {
    tagName: string;
    kind: 'custom-element' | 'component';
    location: SymbolLocation;
    props: Map<string, SymbolLocation>;
    doc: string;
}

export interface MemberDef {
    name: string;
    kind: 'method' | 'state';
    signature: string;
    location: SymbolLocation;
    doc: string;
    sourceLabel?: string;
}

export interface ScopeDef {
    name: string;
    location: SymbolLocation;
    doc: string;
    members: Map<string, MemberDef>;
    spreadFactories: string[];
}

export interface FactoryDef {
    name: string;
    location: SymbolLocation;
    doc: string;
    members: Map<string, MemberDef>;
}

export interface ParsedJsFile {
    filePath: string;
    components: ComponentDef[];
    scopes: ScopeDef[];
    factories: FactoryDef[];
    qiDestructured: Set<string>;
}

export interface ApiEntry {
    key: string; // e.g. "Qi.define", "Qi.ai.createChatSession", "tag:qi-agent-message"
    signature: string;
    doc: string;
    location: SymbolLocation;
}

export type HtmlCursorHit =
    | { kind: 'tag'; tagName: string; startCol: number; endCol: number }
    | { kind: 'attr-prop'; tagName: string; propName: string; attrName: string; startCol: number; endCol: number }
    | { kind: 'scope-name'; scopeName: string; startCol: number; endCol: number }
    | { kind: 'component-name'; componentName: string; startCol: number; endCol: number }
    | { kind: 'expr-ident'; ident: string; enclosingScope: string | null; attrName: string; startCol: number; endCol: number }
    | { kind: 'asset-path'; urlPath: string; startCol: number; endCol: number };

export type JsCursorHit = {
    apiKey: string; // e.g. "Qi.define", "Qi.ai.createChatSession", "Qi.theme.toggle"
    startCol: number;
    endCol: number;
};

const JS_KEYWORDS = new Set([
    'true', 'false', 'null', 'undefined', 'NaN', 'Infinity',
    'in', 'of', 'typeof', 'instanceof', 'new', 'return', 'void',
    'if', 'else', 'for', 'while', 'switch', 'case', 'break', 'continue',
    'const', 'let', 'var', 'function', 'async', 'await', 'this',
    'Math', 'Number', 'String', 'Boolean', 'Array', 'Object', 'JSON', 'Date', 'encodeURIComponent', 'decodeURIComponent',
    'window', 'document', 'console', 'location', 'history', 'localStorage', 'event',
]);

const QI_TEMPLATE_HELPERS: Record<string, string> = {
    $event: '当前触发的原生 DOM Event / CustomEvent 对象',
    $el: '当前绑定指令的宿主 DOM 元素',
    $refs: '作用域内通过 `q-ref="name"` 注册的 DOM 元素字典',
    $api: 'QiUI 内置 REST/JSON 客户端（等同 `Qi.api`）',
    $toast: 'QiUI 提示条函数（等同 `Qi.toast`）',
    $route: '当前路由状态只读信号（`Qi.createRouter().route`）',
    $router: '当前激活的 QiUI 路由器实例',
    $nextTick: '在下一个微任务队列执行回调',
    $emit: '向父级派发冒泡 CustomEvent：`$emit(name, detail)`',
};

const BUILTIN_TAGS = new Set([
    'qi-card',
    'qi-badge',
    'qi-modal',
    'qi-tabs',
    'qi-theme-toggle',
    'qi-agent-message',
]);

const SKIP_DIRS = new Set([
    'node_modules', '.git', 'target', 'dist', 'out', 'build', '.next', '.nuxt', 'coverage', 'data',
]);

function toCamel(kebab: string): string {
    return kebab.replace(/-([a-z0-9])/g, (_, ch: string) => ch.toUpperCase());
}

function toKebab(camel: string): string {
    return camel.replace(/([a-z0-9])([A-Z])/g, '$1-$2').toLowerCase();
}

function buildLineStarts(text: string): number[] {
    const starts = [0];
    for (let i = 0; i < text.length; i++) {
        if (text.charCodeAt(i) === 10) {
            starts.push(i + 1);
        }
    }
    return starts;
}

function offsetToPos(lineStarts: number[], offset: number): { line: number; col: number } {
    let lo = 0;
    let hi = lineStarts.length - 1;
    while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (lineStarts[mid] <= offset) {
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    const line = Math.max(0, hi);
    return { line, col: offset - lineStarts[line] };
}

function extractLeadingDoc(lines: string[], targetLine: number): string {
    const collected: string[] = [];
    let i = targetLine - 1;
    while (i >= 0 && lines[i].trim() === '') i--;
    if (i < 0) return '';

    const trimmed = lines[i].trim();
    if (trimmed.startsWith('//')) {
        while (i >= 0 && lines[i].trim().startsWith('//')) {
            collected.unshift(lines[i].trim().replace(/^\/\/+\s?/, ''));
            i--;
        }
        return collected.join('\n').trim();
    }
    if (trimmed.endsWith('*/')) {
        while (i >= 0) {
            const l = lines[i].trim();
            collected.unshift(l);
            if (l.startsWith('/*')) break;
            i--;
        }
        return collected
            .join('\n')
            .replace(/^\/\*\*?/, '')
            .replace(/\*\/$/, '')
            .split('\n')
            .map((l) => l.replace(/^\s*\*\s?/, '').trim())
            .filter((l) => l.length > 0)
            .join('\n');
    }
    return '';
}

/**
 * If `text[slashIdx]` starts a JS RegExp literal (rather than division), return the index
 * right after the closing `/` (and flags); otherwise return -1.
 */
function trySkipRegexLiteral(text: string, slashIdx: number, limit: number): number {
    // Look backwards past whitespace to decide if `/` can start a regex literal
    let prev = slashIdx - 1;
    while (prev >= 0 && (text[prev] === ' ' || text[prev] === '\t' || text[prev] === '\r' || text[prev] === '\n')) {
        prev--;
    }
    if (prev >= 0) {
        const pch = text[prev];
        const canStartAfterPunct = '(=,:[!&|?{};~+-*%^<>'.includes(pch);
        if (!canStartAfterPunct) {
            // Check keyword like `return /re/`
            let wStart = prev;
            while (wStart > 0 && /[A-Za-z0-9_$]/.test(text[wStart - 1])) wStart--;
            const word = text.slice(wStart, prev + 1);
            if (!['return', 'throw', 'case', 'in', 'of', 'typeof', 'void', 'delete'].includes(word)) {
                return -1;
            }
        }
    }
    let j = slashIdx + 1;
    let inCharClass = false;
    while (j < limit) {
        const c = text[j];
        if (c === '\n' || c === '\r') return -1;
        if (c === '\\') {
            j += 2;
            continue;
        }
        if (c === '[') {
            inCharClass = true;
        } else if (c === ']' && inCharClass) {
            inCharClass = false;
        } else if (c === '/' && !inCharClass) {
            j++;
            while (j < limit && /[a-z]/i.test(text[j])) j++;
            return j;
        }
        j++;
    }
    return -1;
}

/**
 * Find the matching closing delimiter (`}` / `)`) for an opening delimiter at `openIndex`,
 * skipping string literals, template literals, regex literals, and line/block comments.
 */
function findMatchingDelimiter(text: string, openIndex: number, openChar: string, closeChar: string): number {
    let depth = 0;
    let i = openIndex;
    const len = text.length;
    while (i < len) {
        const ch = text[i];
        const next = i + 1 < len ? text[i + 1] : '';

        if (ch === '/' && next === '/') {
            const nl = text.indexOf('\n', i + 2);
            i = nl < 0 ? len : nl + 1;
            continue;
        }
        if (ch === '/' && next === '*') {
            const end = text.indexOf('*/', i + 2);
            i = end < 0 ? len : end + 2;
            continue;
        }
        if (ch === '/') {
            const reEnd = trySkipRegexLiteral(text, i, len);
            if (reEnd > i) {
                i = reEnd;
                continue;
            }
        }
        if (ch === "'" || ch === '"') {
            const quote = ch;
            i++;
            while (i < len) {
                if (text[i] === '\\') {
                    i += 2;
                    continue;
                }
                if (text[i] === quote) {
                    i++;
                    break;
                }
                i++;
            }
            continue;
        }
        if (ch === '`') {
            i++;
            while (i < len) {
                if (text[i] === '\\') {
                    i += 2;
                    continue;
                }
                if (text[i] === '$' && i + 1 < len && text[i + 1] === '{') {
                    const closeExpr = findMatchingDelimiter(text, i + 1, '{', '}');
                    i = closeExpr < 0 ? len : closeExpr + 1;
                    continue;
                }
                if (text[i] === '`') {
                    i++;
                    break;
                }
                i++;
            }
            continue;
        }
        if (ch === openChar) {
            depth++;
        } else if (ch === closeChar) {
            depth--;
            if (depth === 0) return i;
        }
        i++;
    }
    return -1;
}

/**
 * Extract top-level properties, methods, and `...spreadFactory()` calls from an object literal `{ ... }`.
 */
function parseObjectLiteralMembers(
    text: string,
    openBraceIndex: number,
    closeBraceIndex: number,
    filePath: string,
    lineStarts: number[],
    lines: string[],
    sourceLabel?: string,
): { members: Map<string, MemberDef>; spreadFactories: string[] } {
    const members = new Map<string, MemberDef>();
    const spreadFactories: string[] = [];

    let i = openBraceIndex + 1;
    let depth = 0;

    const skipWhitespaceAndComments = () => {
        while (i < closeBraceIndex) {
            const ch = text[i];
            const next = i + 1 < closeBraceIndex ? text[i + 1] : '';
            if (ch === ' ' || ch === '\t' || ch === '\r' || ch === '\n' || ch === ',') {
                i++;
                continue;
            }
            if (ch === '/' && next === '/') {
                const nl = text.indexOf('\n', i + 2);
                i = nl < 0 || nl > closeBraceIndex ? closeBraceIndex : nl + 1;
                continue;
            }
            if (ch === '/' && next === '*') {
                const end = text.indexOf('*/', i + 2);
                i = end < 0 || end > closeBraceIndex ? closeBraceIndex : end + 2;
                continue;
            }
            if (ch === '/') {
                const reEnd = trySkipRegexLiteral(text, i, closeBraceIndex);
                if (reEnd > i) {
                    i = reEnd;
                    continue;
                }
            }
            break;
        }
    };

    const advanceToNextTopLevelComma = () => {
        let localDepth = 0;
        while (i < closeBraceIndex) {
            const ch = text[i];
            const next = i + 1 < closeBraceIndex ? text[i + 1] : '';
            if (ch === '/' && next === '/') {
                const nl = text.indexOf('\n', i + 2);
                i = nl < 0 || nl > closeBraceIndex ? closeBraceIndex : nl + 1;
                continue;
            }
            if (ch === '/' && next === '*') {
                const end = text.indexOf('*/', i + 2);
                i = end < 0 || end > closeBraceIndex ? closeBraceIndex : end + 2;
                continue;
            }
            if (ch === '/') {
                const reEnd = trySkipRegexLiteral(text, i, closeBraceIndex);
                if (reEnd > i) {
                    i = reEnd;
                    continue;
                }
            }
            if (ch === "'" || ch === '"' || ch === '`') {
                const quote = ch;
                i++;
                while (i < closeBraceIndex) {
                    if (text[i] === '\\') { i += 2; continue; }
                    if (quote === '`' && text[i] === '$' && text[i + 1] === '{') {
                        const closeExpr = findMatchingDelimiter(text, i + 1, '{', '}');
                        i = closeExpr < 0 ? closeBraceIndex : closeExpr + 1;
                        continue;
                    }
                    if (text[i] === quote) { i++; break; }
                    i++;
                }
                continue;
            }
            if (ch === '{' || ch === '(' || ch === '[') {
                localDepth++;
            } else if (ch === '}' || ch === ')' || ch === ']') {
                if (localDepth > 0) localDepth--;
            } else if (ch === ',' && localDepth === 0) {
                i++;
                return;
            }
            i++;
        }
    };

    while (i < closeBraceIndex) {
        skipWhitespaceAndComments();
        if (i >= closeBraceIndex) break;

        // Spread property: ...createPortfolioModule(...)
        if (text.startsWith('...', i)) {
            const rest = text.slice(i + 3, closeBraceIndex);
            const spreadMatch = rest.match(/^\s*([A-Za-z_$][\w$]*)\s*\(/);
            if (spreadMatch) {
                spreadFactories.push(spreadMatch[1]);
            }
            advanceToNextTopLevelComma();
            continue;
        }

        const slice = text.slice(i, closeBraceIndex);
        // Method shorthand: [async ]name(params) { ... }
        const methodMatch = slice.match(/^(async\s+)?(get\s+|set\s+)?([A-Za-z_$][\w$]*)\s*\(([^)]*)\)\s*\{/);
        if (methodMatch) {
            const isAsync = Boolean(methodMatch[1]);
            const accessor = (methodMatch[2] || '').trim();
            const name = methodMatch[3];
            const params = methodMatch[4].replace(/\s+/g, ' ').trim();
            const nameOffset = i + methodMatch[0].indexOf(name);
            const pos = offsetToPos(lineStarts, nameOffset);
            const openBody = i + methodMatch[0].length - 1;
            const closeBody = findMatchingDelimiter(text, openBody, '{', '}');
            const prefix = isAsync ? 'async ' : accessor ? `${accessor} ` : '';
            members.set(name, {
                name,
                kind: 'method',
                signature: `${prefix}${name}(${params})`,
                location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + name.length },
                doc: extractLeadingDoc(lines, pos.line),
                sourceLabel,
            });
            i = closeBody >= 0 ? closeBody + 1 : closeBraceIndex;
            continue;
        }

        // Key-value property: name: value
        const propMatch = slice.match(/^([A-Za-z_$][\w$]*)\s*:/);
        if (propMatch) {
            const name = propMatch[1];
            const nameOffset = i;
            const pos = offsetToPos(lineStarts, nameOffset);
            const afterColon = i + propMatch[0].length;
            const valPreviewRaw = text.slice(afterColon, Math.min(closeBraceIndex, afterColon + 80));
            const arrowMatch = valPreviewRaw.match(/^\s*(async\s+)?(\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>/);
            const fnMatch = valPreviewRaw.match(/^\s*(async\s+)?function\s*\(([^)]*)\)/);
            if (arrowMatch || fnMatch) {
                const isAsync = Boolean(arrowMatch?.[1] || fnMatch?.[1]);
                const params = (arrowMatch ? arrowMatch[2] : `(${fnMatch?.[2] || ''})`).replace(/\s+/g, ' ').trim();
                members.set(name, {
                    name,
                    kind: 'method',
                    signature: `${isAsync ? 'async ' : ''}${name}${params.startsWith('(') ? params : `(${params})`}`,
                    location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + name.length },
                    doc: extractLeadingDoc(lines, pos.line),
                    sourceLabel,
                });
            } else {
                const firstLine = valPreviewRaw.split('\n')[0].trim().replace(/,$/, '');
                const shortVal = firstLine.length > 48 ? firstLine.slice(0, 48) + '…' : firstLine;
                members.set(name, {
                    name,
                    kind: 'state',
                    signature: `${name}: ${shortVal || 'unknown'}`,
                    location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + name.length },
                    doc: extractLeadingDoc(lines, pos.line),
                    sourceLabel,
                });
            }
            i = afterColon;
            advanceToNextTopLevelComma();
            continue;
        }

        // Shorthand property: foo,
        const shortMatch = slice.match(/^([A-Za-z_$][\w$]*)\s*(?=,|\}|$|\n)/);
        if (shortMatch) {
            const name = shortMatch[1];
            const pos = offsetToPos(lineStarts, i);
            members.set(name, {
                name,
                kind: 'state',
                signature: name,
                location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + name.length },
                doc: extractLeadingDoc(lines, pos.line),
                sourceLabel,
            });
            i += shortMatch[0].length;
            continue;
        }

        // Fallback advance
        if (depth === 0) {
            advanceToNextTopLevelComma();
        } else {
            i++;
        }
    }

    return { members, spreadFactories };
}

/**
 * Find the final `return { ... }` object literal inside a function body.
 */
function findReturnedObjectBounds(text: string, bodyStart: number, bodyEnd: number): { open: number; close: number } | null {
    // Walk top-level statements inside the function body to locate `return {`
    let i = bodyStart + 1;
    let depth = 0;
    let lastFound: { open: number; close: number } | null = null;
    while (i < bodyEnd) {
        const ch = text[i];
        const next = i + 1 < bodyEnd ? text[i + 1] : '';
        if (ch === '/' && next === '/') {
            const nl = text.indexOf('\n', i + 2);
            i = nl < 0 || nl > bodyEnd ? bodyEnd : nl + 1;
            continue;
        }
        if (ch === '/' && next === '*') {
            const end = text.indexOf('*/', i + 2);
            i = end < 0 || end > bodyEnd ? bodyEnd : end + 2;
            continue;
        }
        if (ch === '/') {
            const reEnd = trySkipRegexLiteral(text, i, bodyEnd);
            if (reEnd > i) {
                i = reEnd;
                continue;
            }
        }
        if (ch === "'" || ch === '"' || ch === '`') {
            const quote = ch;
            i++;
            while (i < bodyEnd) {
                if (text[i] === '\\') { i += 2; continue; }
                if (quote === '`' && text[i] === '$' && text[i + 1] === '{') {
                    const closeExpr = findMatchingDelimiter(text, i + 1, '{', '}');
                    i = closeExpr < 0 ? bodyEnd : closeExpr + 1;
                    continue;
                }
                if (text[i] === quote) { i++; break; }
                i++;
            }
            continue;
        }
        if (ch === '{' || ch === '(' || ch === '[') {
            depth++;
            i++;
            continue;
        }
        if (ch === '}' || ch === ')' || ch === ']') {
            if (depth > 0) depth--;
            i++;
            continue;
        }
        if (depth === 0 && text.startsWith('return', i)) {
            const beforeOk = i === bodyStart + 1 || !/[\w$]/.test(text[i - 1]);
            const after = text.slice(i + 6, bodyEnd);
            const m = after.match(/^(\s*)\{/);
            if (beforeOk && m) {
                const open = i + 6 + m[1].length;
                const close = findMatchingDelimiter(text, open, '{', '}');
                if (close > open && close <= bodyEnd) {
                    lastFound = { open, close };
                    i = close + 1;
                    continue;
                }
            }
        }
        i++;
    }
    return lastFound;
}

export function parseJsFile(filePath: string, content: string): ParsedJsFile {
    const lineStarts = buildLineStarts(content);
    const lines = content.split('\n');
    const components: ComponentDef[] = [];
    const scopes: ScopeDef[] = [];
    const factories: FactoryDef[] = [];
    const qiDestructured = new Set<string>();

    // 1. Detect `const { define, html, scope, ... } = window.Qi` or `= Qi`
    const destructRe = /(?:const|let|var)\s*\{([^}]+)\}\s*=\s*(?:window\.)?(?:Qi|qi)\b/g;
    let dm: RegExpExecArray | null;
    while ((dm = destructRe.exec(content)) !== null) {
        for (const part of dm[1].split(',')) {
            const clean = part.trim().split(':')[0].trim();
            if (/^[A-Za-z_$][\w$]*$/.test(clean)) {
                qiDestructured.add(clean);
            }
        }
    }

    // 2. Detect `Qi.define('tag-name', ...)` / `define('tag-name', ...)` and `Qi.component('name', ...)`
    const defineRe = /\b(?:(?:window\.)?[Qq]i\.)?(define|component)\s*\(\s*['"]([a-zA-Z0-9_-]+)['"]/g;
    let m: RegExpExecArray | null;
    while ((m = defineRe.exec(content)) !== null) {
        const fnName = m[1];
        const tagName = m[2];
        const callText = m[0];
        const isExplicitQi = callText.includes('Qi.') || callText.includes('qi.');
        if (!isExplicitQi && !qiDestructured.has(fnName)) continue;

        const openParen = content.indexOf('(', m.index);
        const closeParen = openParen >= 0 ? findMatchingDelimiter(content, openParen, '(', ')') : -1;
        const nameOffset = content.indexOf(tagName, m.index);
        const pos = offsetToPos(lineStarts, nameOffset >= 0 ? nameOffset : m.index);
        const doc = extractLeadingDoc(lines, offsetToPos(lineStarts, m.index).line);

        const props = new Map<string, SymbolLocation>();
        if (openParen >= 0 && closeParen > openParen) {
            const bodySlice = content.slice(openParen, closeParen);
            const propUseRe = /\bprops\.([A-Za-z_$][\w$]*)\b/g;
            let pm: RegExpExecArray | null;
            while ((pm = propUseRe.exec(bodySlice)) !== null) {
                const propName = pm[1];
                if (!props.has(propName)) {
                    const pOffset = openParen + pm.index + 'props.'.length;
                    const pPos = offsetToPos(lineStarts, pOffset);
                    props.set(propName, {
                        filePath,
                        line: pPos.line,
                        col: pPos.col,
                        endCol: pPos.col + propName.length,
                    });
                }
            }
        }

        components.push({
            tagName,
            kind: fnName === 'define' ? 'custom-element' : 'component',
            location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + tagName.length },
            props,
            doc,
        });
    }

    // 3. Detect `Qi.scope('scopeName', (...) => ({ ... }) | (...) => { return { ... }; })`
    const scopeRe = /\b(?:(?:window\.)?[Qq]i\.)?scope\s*\(\s*['"]([A-Za-z_$][\w$-]*)['"]/g;
    while ((m = scopeRe.exec(content)) !== null) {
        const scopeName = m[1];
        const callText = m[0];
        const isExplicitQi = callText.includes('Qi.') || callText.includes('qi.');
        if (!isExplicitQi && !qiDestructured.has('scope')) continue;

        const openParen = content.indexOf('(', m.index);
        const closeParen = openParen >= 0 ? findMatchingDelimiter(content, openParen, '(', ')') : -1;
        const nameOffset = content.indexOf(scopeName, m.index);
        const pos = offsetToPos(lineStarts, nameOffset >= 0 ? nameOffset : m.index);
        const doc = extractLeadingDoc(lines, offsetToPos(lineStarts, m.index).line);

        let members = new Map<string, MemberDef>();
        let spreadFactories: string[] = [];

        if (openParen >= 0 && closeParen > openParen) {
            // Locate callback body `{` or `({`
            const callBody = content.slice(openParen, closeParen);
            const arrowIdx = callBody.indexOf('=>');
            const fnIdx = callBody.indexOf('function');
            const startSearch = arrowIdx >= 0 ? openParen + arrowIdx + 2 : fnIdx >= 0 ? openParen + fnIdx : openParen;
            let braceIdx = content.indexOf('{', startSearch);
            if (braceIdx >= 0 && braceIdx < closeParen) {
                const closeBrace = findMatchingDelimiter(content, braceIdx, '{', '}');
                if (closeBrace > braceIdx) {
                    // Check if it's `=> ({ ... })` vs `=> { ... return { ... }; }`
                    const beforeBrace = content.slice(startSearch, braceIdx).trim();
                    if (beforeBrace.endsWith('(')) {
                        const parsed = parseObjectLiteralMembers(
                            content, braceIdx, closeBrace, filePath, lineStarts, lines, path.basename(filePath),
                        );
                        members = parsed.members;
                        spreadFactories = parsed.spreadFactories;
                    } else {
                        const retBounds = findReturnedObjectBounds(content, braceIdx, closeBrace);
                        if (retBounds) {
                            const parsed = parseObjectLiteralMembers(
                                content, retBounds.open, retBounds.close, filePath, lineStarts, lines, path.basename(filePath),
                            );
                            members = parsed.members;
                            spreadFactories = parsed.spreadFactories;
                        }
                    }
                }
            }
        }

        scopes.push({
            name: scopeName,
            location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + scopeName.length },
            doc,
            members,
            spreadFactories,
        });
    }

    // 4. Detect module factory functions: `export function createXxxModule(...) { ... return { ... }; }`
    const factoryRe = /(?:export\s+)?function\s+([A-Za-z_$][\w$]*)\s*\([^)]*\)\s*\{/g;
    while ((m = factoryRe.exec(content)) !== null) {
        const fnName = m[1];
        const openBrace = m.index + m[0].length - 1;
        const closeBrace = findMatchingDelimiter(content, openBrace, '{', '}');
        if (closeBrace <= openBrace) continue;

        const retBounds = findReturnedObjectBounds(content, openBrace, closeBrace);
        if (!retBounds) continue;

        const nameOffset = content.indexOf(fnName, m.index);
        const pos = offsetToPos(lineStarts, nameOffset >= 0 ? nameOffset : m.index);
        const doc = extractLeadingDoc(lines, pos.line);
        const parsed = parseObjectLiteralMembers(
            content, retBounds.open, retBounds.close, filePath, lineStarts, lines, path.basename(filePath),
        );
        if (parsed.members.size > 0) {
            factories.push({
                name: fnName,
                location: { filePath, line: pos.line, col: pos.col, endCol: pos.col + fnName.length },
                doc,
                members: parsed.members,
            });
        }
    }

    return { filePath, components, scopes, factories, qiDestructured };
}

/**
 * Parse `qiui.d.ts` into a lookup map for `Qi.*`, `Qi.ai.*`, `Qi.theme.*`, and built-in `<qi-*>` elements.
 */
export function parseQiuiDts(filePath: string, content: string): Map<string, ApiEntry> {
    const entries = new Map<string, ApiEntry>();
    const lines = content.split('\n');

    const sectionTargets: Array<{ iface: string; prefix: string }> = [
        { iface: 'export interface QiFramework', prefix: 'Qi.' },
        { iface: 'export interface AiNamespace', prefix: 'Qi.ai.' },
        { iface: 'export interface ThemeController', prefix: 'Qi.theme.' },
        { iface: 'export interface ApiClient', prefix: 'Qi.api.' },
    ];

    for (const { iface, prefix } of sectionTargets) {
        const startLine = lines.findIndex((l) => l.includes(iface));
        if (startLine < 0) continue;
        let depth = 0;
        for (let ln = startLine; ln < lines.length; ln++) {
            const raw = lines[ln];
            const prevDepth = depth;
            for (const ch of raw) {
                if (ch === '{') depth++;
                else if (ch === '}') depth--;
            }
            if (ln > startLine && depth <= 0) break;
            if (prevDepth !== 1) continue;

            const trimmed = raw.trim();
            if (!trimmed || trimmed.startsWith('//') || trimmed.startsWith('/*') || trimmed.startsWith('*')) continue;

            const m = raw.match(/^\s+(?:readonly\s+)?([A-Za-z_$][\w$]*)\s*(?:<|\(|:)/);
            if (m) {
                const name = m[1];
                const col = raw.indexOf(name);
                const doc = extractLeadingDoc(lines, ln);
                let sig = trimmed;
                let endLn = ln;
                while (!sig.endsWith(';') && endLn + 1 < lines.length && endLn < ln + 8) {
                    endLn++;
                    sig += ' ' + lines[endLn].trim();
                }
                entries.set(prefix + name, {
                    key: prefix + name,
                    signature: sig.replace(/\s+/g, ' ').replace(/;$/, ''),
                    doc,
                    location: { filePath, line: ln, col, endCol: col + name.length },
                });
            }
        }
    }

    // Built-in element interfaces
    const tagToIface: Record<string, string> = {
        'qi-card': 'export interface QiCardElement',
        'qi-badge': 'export interface QiBadgeElement',
        'qi-modal': 'export interface QiModalElement',
        'qi-tabs': 'export interface QiTabsElement',
        'qi-theme-toggle': 'export interface QiThemeToggleElement',
        'qi-agent-message': 'export interface QiAgentMessageElement',
    };
    for (const [tag, iface] of Object.entries(tagToIface)) {
        const ln = lines.findIndex((l) => l.includes(iface));
        if (ln >= 0) {
            const col = lines[ln].indexOf('Qi');
            entries.set('tag:' + tag, {
                key: 'tag:' + tag,
                signature: `<${tag}> (${iface.replace('export interface ', '')})`,
                doc: extractLeadingDoc(lines, ln) || `QiUI 内置 Web Component \`<${tag}>\``,
                location: { filePath, line: ln, col: Math.max(0, col), endCol: Math.max(0, col) + tag.length },
            });
        }
    }

    return entries;
}

/**
 * Find the enclosing `q-scope="name"` for a given offset in HTML.
 */
function findEnclosingScope(htmlText: string, offset: number): string | null {
    const before = htmlText.slice(0, offset);
    const matches = [...before.matchAll(/\bq-scope\s*=\s*["']([A-Za-z_$][\w$-]*)["']/g)];
    if (matches.length === 0) return null;
    return matches[matches.length - 1][1];
}

/**
 * Analyze what QiUI symbol the cursor is currently positioned on in an HTML document.
 */
export function analyzeHtmlCursor(htmlText: string, line: number, character: number): HtmlCursorHit | null {
    const lineStarts = buildLineStarts(htmlText);
    if (line < 0 || line >= lineStarts.length) return null;
    const lineStart = lineStarts[line];
    const lineEnd = line + 1 < lineStarts.length ? lineStarts[line + 1] - 1 : htmlText.length;
    const lineText = htmlText.slice(lineStart, lineEnd);
    const offset = lineStart + Math.min(character, lineText.length);

    // Find enclosing HTML tag `< ... >` around cursor
    const tagStart = htmlText.lastIndexOf('<', offset);
    const prevTagEnd = htmlText.lastIndexOf('>', Math.max(0, offset - 1));
    if (tagStart < 0 || tagStart < prevTagEnd) return null;
    const tagEnd = htmlText.indexOf('>', offset);
    if (tagEnd < 0) return null;

    const tagContent = htmlText.slice(tagStart, tagEnd + 1);
    const relOffset = offset - tagStart;

    // 1. Tag name check: `<qi-price-chart ...>` or `</qi-price-chart>`
    const tagNameMatch = tagContent.match(/^<\/?\s*([a-zA-Z][a-zA-Z0-9-]*)/);
    if (!tagNameMatch) return null;
    const tagName = tagNameMatch[1];
    const tagNameStart = tagContent.indexOf(tagName);
    const tagNameEnd = tagNameStart + tagName.length;
    if (relOffset >= tagNameStart && relOffset <= tagNameEnd) {
        if (tagName.includes('-')) {
            const absStart = tagStart + tagNameStart;
            const startCol = absStart - lineStart;
            return { kind: 'tag', tagName, startCol, endCol: startCol + tagName.length };
        }
        return null;
    }

    // 2. Scan attributes inside tagContent
    const attrRe = /([:@a-zA-Z0-9_.-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'))?/g;
    attrRe.lastIndex = tagNameEnd;
    let am: RegExpExecArray | null;
    while ((am = attrRe.exec(tagContent)) !== null) {
        const attrName = am[1];
        const attrStart = am.index;
        const attrNameEnd = attrStart + attrName.length;
        const fullEnd = attrStart + am[0].length;
        if (relOffset < attrStart || relOffset > fullEnd) continue;

        // Cursor on attribute name (e.g., `:history` on custom element or `:series` on `q-component="price-chart"`)
        if (relOffset >= attrStart && relOffset <= attrNameEnd) {
            const qCompMatch = tagContent.match(/\bq-component\s*=\s*["']([A-Za-z0-9_-]+)["']/);
            const targetCompName = tagName.includes('-') ? tagName : (qCompMatch ? qCompMatch[1] : '');
            if (targetCompName) {
                const rawProp = attrName.startsWith(':')
                    ? attrName.slice(1)
                    : attrName.startsWith('q-bind:')
                        ? attrName.slice(7)
                        : attrName;
                if (!rawProp.startsWith('@') && !rawProp.startsWith('q-') && rawProp !== 'class' && rawProp !== 'style' && rawProp !== 'id') {
                    const absStart = tagStart + attrStart;
                    const startCol = absStart - lineStart;
                    return {
                        kind: 'attr-prop',
                        tagName: targetCompName,
                        propName: toCamel(rawProp),
                        attrName,
                        startCol,
                        endCol: startCol + attrName.length,
                    };
                }
            }
            return null;
        }

        // Cursor inside attribute value `"..."` or `'...'`
        const rawVal = am[2] !== undefined ? am[2] : am[3];
        if (rawVal === undefined) return null;
        const quoteChar = am[2] !== undefined ? '"' : "'";
        const valQuoteStart = am[0].indexOf(quoteChar);
        if (valQuoteStart < 0) return null;
        const valStartInTag = attrStart + valQuoteStart + 1;
        const valEndInTag = valStartInTag + rawVal.length;
        if (relOffset < valStartInTag || relOffset > valEndInTag) return null;

        // 2a. `q-scope="zhitouApp"`
        if (attrName === 'q-scope') {
            const trimmed = rawVal.trim();
            if (/^[A-Za-z_$][\w$-]*$/.test(trimmed)) {
                const absStart = tagStart + valStartInTag + rawVal.indexOf(trimmed);
                const startCol = absStart - lineStart;
                return { kind: 'scope-name', scopeName: trimmed, startCol, endCol: startCol + trimmed.length };
            }
            return null;
        }

        // 2b. `q-component="myComp"`
        if (attrName === 'q-component') {
            const trimmed = rawVal.trim();
            if (/^[A-Za-z_$][\w$-]*$/.test(trimmed)) {
                const absStart = tagStart + valStartInTag + rawVal.indexOf(trimmed);
                const startCol = absStart - lineStart;
                return { kind: 'component-name', componentName: trimmed, startCol, endCol: startCol + trimmed.length };
            }
            return null;
        }

        // 2c. `src="/static/..."` or `href="/static/..."`
        if (attrName === 'src' || attrName === 'href') {
            const urlPath = rawVal.trim();
            if (urlPath && !/^https?:\/\//.test(urlPath) && !urlPath.startsWith('#') && !urlPath.startsWith('data:')) {
                const absStart = tagStart + valStartInTag;
                const startCol = absStart - lineStart;
                return { kind: 'asset-path', urlPath, startCol, endCol: startCol + rawVal.length };
            }
            return null;
        }

        // 2d. QiUI reactive directive / event / bind expression
        const isQiExprAttr =
            attrName.startsWith('@') ||
            attrName.startsWith(':') ||
            attrName.startsWith('q-on:') ||
            attrName.startsWith('q-bind:') ||
            attrName === 'q-text' ||
            attrName === 'q-html' ||
            attrName === 'q-show' ||
            attrName === 'q-if' ||
            attrName === 'q-for' ||
            attrName === 'q-key' ||
            attrName === 'q-model';
        if (!isQiExprAttr) return null;

        const cursorInVal = relOffset - valStartInTag;
        // Find identifier under cursor
        let idStart = cursorInVal;
        let idEnd = cursorInVal;
        while (idStart > 0 && /[A-Za-z0-9_$]/.test(rawVal[idStart - 1])) idStart--;
        while (idEnd < rawVal.length && /[A-Za-z0-9_$]/.test(rawVal[idEnd])) idEnd++;
        if (idEnd <= idStart) return null;

        const ident = rawVal.slice(idStart, idEnd);
        if (!/^[A-Za-z_$][\w$]*$/.test(ident) || JS_KEYWORDS.has(ident)) return null;

        // If preceded by `.` (like `portfolio.holdings`), only treat root identifier as scope member unless user is on root
        if (idStart > 0 && rawVal[idStart - 1] === '.') {
            return null;
        }

        const absStart = tagStart + valStartInTag + idStart;
        const startCol = absStart - lineStart;
        return {
            kind: 'expr-ident',
            ident,
            enclosingScope: findEnclosingScope(htmlText, offset),
            attrName,
            startCol,
            endCol: startCol + ident.length,
        };
    }

    return null;
}

/**
 * Analyze whether cursor in a JS/TS file is on a `Qi.*` / `window.Qi.*` / `Qi.ai.*` / `Qi.theme.*` API call.
 */
export function analyzeJsCursor(jsText: string, line: number, character: number, qiDestructured?: Set<string>): JsCursorHit | null {
    const lines = jsText.split('\n');
    if (line < 0 || line >= lines.length) return null;
    const lineText = lines[line];
    const col = Math.min(character, lineText.length);

    let start = col;
    let end = col;
    while (start > 0 && /[A-Za-z0-9_$]/.test(lineText[start - 1])) start--;
    while (end < lineText.length && /[A-Za-z0-9_$]/.test(lineText[end])) end++;
    if (end <= start) return null;

    const word = lineText.slice(start, end);
    const before = lineText.slice(0, start);

    // Check `Qi.ai.<word>` or `window.Qi.ai.<word>` or `ai.<word>`
    if (/(?:(?:window\.)?[Qq]i\.)ai\.$/.test(before) || (qiDestructured?.has('ai') && /\bai\.$/.test(before))) {
        return { apiKey: `Qi.ai.${word}`, startCol: start, endCol: end };
    }
    // Check `Qi.theme.<word>` or `theme.<word>`
    if (/(?:(?:window\.)?[Qq]i\.)theme\.$/.test(before) || (qiDestructured?.has('theme') && /\btheme\.$/.test(before))) {
        return { apiKey: `Qi.theme.${word}`, startCol: start, endCol: end };
    }
    // Check `Qi.api.<word>` or `api.<word>`
    if (/(?:(?:window\.)?[Qq]i\.)api\.$/.test(before) || (qiDestructured?.has('api') && /\bapi\.$/.test(before))) {
        return { apiKey: `Qi.api.${word}`, startCol: start, endCol: end };
    }
    // Check `Qi.<word>` or `window.Qi.<word>`
    if (/(?:window\.)?[Qq]i\.$/.test(before)) {
        return { apiKey: `Qi.${word}`, startCol: start, endCol: end };
    }
    // Check destructured top-level Qi member: `const { define, html, scope } = window.Qi`
    if (qiDestructured && qiDestructured.has(word) && !/\.$/.test(before)) {
        return { apiKey: `Qi.${word}`, startCol: start, endCol: end };
    }
    return null;
}

export class QiuiWorkspaceIndex {
    private readonly files = new Map<string, ParsedJsFile>();
    private readonly apiDocs = new Map<string, ApiEntry>();
    private readonly roots: string[] = [];

    constructor(dtsPath?: string) {
        if (dtsPath && fs.existsSync(dtsPath)) {
            this.loadDts(dtsPath);
        }
    }

    loadDts(dtsPath: string): void {
        try {
            const content = fs.readFileSync(dtsPath, 'utf8');
            const parsed = parseQiuiDts(dtsPath, content);
            this.apiDocs.clear();
            for (const [k, v] of parsed) this.apiDocs.set(k, v);
        } catch {
            // ignore unreadable dts
        }
    }

    scanWorkspace(rootDir: string): void {
        if (!rootDir || !fs.existsSync(rootDir)) return;
        if (!this.roots.includes(rootDir)) this.roots.push(rootDir);
        const walk = (dir: string, depth: number) => {
            if (depth > 6) return;
            let entries: fs.Dirent[];
            try {
                entries = fs.readdirSync(dir, { withFileTypes: true });
            } catch {
                return;
            }
            for (const entry of entries) {
                if (entry.name.startsWith('.') && entry.name !== '.qi') continue;
                if (entry.isDirectory()) {
                    if (SKIP_DIRS.has(entry.name)) continue;
                    walk(path.join(dir, entry.name), depth + 1);
                } else if (entry.isFile() && /\.(?:js|mjs|ts)$/.test(entry.name) && !entry.name.endsWith('.d.ts')) {
                    const full = path.join(dir, entry.name);
                    this.indexFileFromDisk(full);
                }
            }
        };
        walk(rootDir, 0);
    }

    indexFileFromDisk(filePath: string): void {
        try {
            const stat = fs.statSync(filePath);
            if (stat.size > 512 * 1024) return; // skip huge minified bundles
            const content = fs.readFileSync(filePath, 'utf8');
            this.indexFile(filePath, content);
        } catch {
            // ignore
        }
    }

    indexFile(filePath: string, content: string): void {
        this.files.set(filePath, parseJsFile(filePath, content));
    }

    removeFile(filePath: string): void {
        this.files.delete(filePath);
    }

    getParsedFile(filePath: string): ParsedJsFile | undefined {
        return this.files.get(filePath);
    }

    findComponent(tagName: string): ComponentDef | undefined {
        const lower = tagName.toLowerCase();
        for (const parsed of this.files.values()) {
            const hit = parsed.components.find((c) => c.tagName.toLowerCase() === lower);
            if (hit) return hit;
        }
        return undefined;
    }

    listComponents(): ComponentDef[] {
        const out: ComponentDef[] = [];
        for (const parsed of this.files.values()) {
            out.push(...parsed.components);
        }
        return out;
    }

    findScope(scopeName: string): ScopeDef | undefined {
        for (const parsed of this.files.values()) {
            const hit = parsed.scopes.find((s) => s.name === scopeName);
            if (hit) return hit;
        }
        return undefined;
    }

    findFactory(factoryName: string): FactoryDef | undefined {
        for (const parsed of this.files.values()) {
            const hit = parsed.factories.find((f) => f.name === factoryName);
            if (hit) return hit;
        }
        return undefined;
    }

    getScopeMembers(scopeName: string | null): Map<string, MemberDef> {
        const merged = new Map<string, MemberDef>();
        const targetScopes: ScopeDef[] = [];
        if (scopeName) {
            const sc = this.findScope(scopeName);
            if (sc) targetScopes.push(sc);
        } else {
            for (const parsed of this.files.values()) {
                targetScopes.push(...parsed.scopes);
            }
        }
        for (const sc of targetScopes) {
            for (const facName of sc.spreadFactories) {
                const fac = this.findFactory(facName);
                if (fac) {
                    for (const [k, v] of fac.members) merged.set(k, v);
                }
            }
            for (const [k, v] of sc.members) {
                merged.set(k, v);
            }
        }
        return merged;
    }

    getApiEntry(apiKey: string): ApiEntry | undefined {
        return this.apiDocs.get(apiKey);
    }

    resolveAssetPath(htmlFilePath: string, urlPath: string): SymbolLocation | null {
        const cleanUrl = urlPath.split('?')[0].split('#')[0];
        const htmlDir = path.dirname(htmlFilePath);
        const rel = cleanUrl.replace(/^\/+/, '');
        const candidates: string[] = [
            path.resolve(htmlDir, rel),
        ];
        if (rel.startsWith('static/')) {
            const stripped = rel.slice('static/'.length);
            candidates.push(path.resolve(htmlDir, stripped));
            for (const root of this.roots) {
                candidates.push(path.join(root, 'web', stripped));
                candidates.push(path.join(root, 'static', stripped));
            }
        }
        for (const root of this.roots) {
            candidates.push(path.join(root, rel));
        }
        for (const cand of candidates) {
            if (fs.existsSync(cand) && fs.statSync(cand).isFile()) {
                return { filePath: cand, line: 0, col: 0, endCol: 0 };
            }
        }
        return null;
    }

    resolveHtmlDefinition(
        htmlFilePath: string,
        htmlText: string,
        line: number,
        character: number,
    ): { location: SymbolLocation; hit: HtmlCursorHit } | null {
        const hit = analyzeHtmlCursor(htmlText, line, character);
        if (!hit) return null;

        if (hit.kind === 'tag') {
            const comp = this.findComponent(hit.tagName);
            if (comp) return { location: comp.location, hit };
            if (BUILTIN_TAGS.has(hit.tagName)) {
                const api = this.apiDocs.get('tag:' + hit.tagName);
                if (api) return { location: api.location, hit };
            }
            return null;
        }

        if (hit.kind === 'attr-prop') {
            const comp = this.findComponent(hit.tagName);
            if (comp) {
                const propLoc = comp.props.get(hit.propName) || comp.props.get(toKebab(hit.propName));
                return { location: propLoc || comp.location, hit };
            }
            if (BUILTIN_TAGS.has(hit.tagName)) {
                const api = this.apiDocs.get('tag:' + hit.tagName);
                if (api) return { location: api.location, hit };
            }
            return null;
        }

        if (hit.kind === 'scope-name') {
            const sc = this.findScope(hit.scopeName);
            if (sc) return { location: sc.location, hit };
            return null;
        }

        if (hit.kind === 'component-name') {
            const comp = this.findComponent(hit.componentName);
            if (comp) return { location: comp.location, hit };
            return null;
        }

        if (hit.kind === 'asset-path') {
            const loc = this.resolveAssetPath(htmlFilePath, hit.urlPath);
            if (loc) return { location: loc, hit };
            return null;
        }

        if (hit.kind === 'expr-ident') {
            const members = this.getScopeMembers(hit.enclosingScope);
            const member = members.get(hit.ident);
            if (member) return { location: member.location, hit };
            return null;
        }

        return null;
    }

    resolveHtmlHover(
        htmlFilePath: string,
        htmlText: string,
        line: number,
        character: number,
    ): { markdown: string; hit: HtmlCursorHit } | null {
        const hit = analyzeHtmlCursor(htmlText, line, character);
        if (!hit) return null;

        const relPath = (fp: string) => {
            for (const r of this.roots) {
                if (fp.startsWith(r)) return path.relative(r, fp);
            }
            return path.relative(path.dirname(htmlFilePath), fp);
        };

        if (hit.kind === 'tag') {
            const comp = this.findComponent(hit.tagName);
            if (!comp) return null; // let HTML customData handle built-in tags
            const propList = [...comp.props.keys()].map((p) => `\`:${toKebab(p)}\``).join(' · ');
            const parts = [
                `**QiUI 自定义组件** \`<${comp.tagName}>\``,
                comp.doc ? comp.doc : '',
                propList ? `**Props**：${propList}` : '',
                `定义于 \`${relPath(comp.location.filePath)}:${comp.location.line + 1}\``,
            ].filter(Boolean);
            return { markdown: parts.join('\n\n'), hit };
        }

        if (hit.kind === 'attr-prop') {
            const comp = this.findComponent(hit.tagName);
            if (!comp) return null;
            const propLoc = comp.props.get(hit.propName);
            const parts = [
                `\`<${comp.tagName}>\` 属性 \`${hit.attrName}\` → \`props.${hit.propName}\``,
                propLoc
                    ? `使用于 \`${relPath(propLoc.filePath)}:${propLoc.line + 1}\``
                    : `组件定义于 \`${relPath(comp.location.filePath)}:${comp.location.line + 1}\``,
            ];
            return { markdown: parts.join('\n\n'), hit };
        }

        if (hit.kind === 'component-name') {
            const comp = this.findComponent(hit.componentName);
            if (!comp) return null;
            const propList = [...comp.props.keys()].map((p) => `\`:${toKebab(p)}\``).join(' · ');
            const parts = [
                `**QiUI 函数组件** \`Qi.component('${comp.tagName}')\``,
                comp.doc ? comp.doc : '',
                propList ? `**Props**：${propList}` : '',
                `定义于 \`${relPath(comp.location.filePath)}:${comp.location.line + 1}\``,
            ].filter(Boolean);
            return { markdown: parts.join('\n\n'), hit };
        }

        if (hit.kind === 'scope-name') {
            const sc = this.findScope(hit.scopeName);
            if (!sc) return null;
            const members = this.getScopeMembers(sc.name);
            const methodsCount = [...members.values()].filter((m) => m.kind === 'method').length;
            const statesCount = members.size - methodsCount;
            const parts = [
                `**QiUI 作用域** \`Qi.scope('${sc.name}')\``,
                sc.doc ? sc.doc : '',
                `包含 **${statesCount}** 个响应式状态、**${methodsCount}** 个方法（${sc.spreadFactories.length} 个模块）`,
                `定义于 \`${relPath(sc.location.filePath)}:${sc.location.line + 1}\``,
            ].filter(Boolean);
            return { markdown: parts.join('\n\n'), hit };
        }

        if (hit.kind === 'expr-ident') {
            if (hit.ident in QI_TEMPLATE_HELPERS) {
                return {
                    markdown: `**QiUI 模板内置变量** \`${hit.ident}\`\n\n${QI_TEMPLATE_HELPERS[hit.ident]}`,
                    hit,
                };
            }
            const members = this.getScopeMembers(hit.enclosingScope);
            const member = members.get(hit.ident);
            if (!member) return null;
            const badge = member.kind === 'method' ? 'QiUI 作用域方法' : 'QiUI 响应式状态';
            const parts = [
                '```js\n' + member.signature + '\n```',
                member.doc ? member.doc : '',
                `*${badge}* · \`${relPath(member.location.filePath)}:${member.location.line + 1}\``,
            ].filter(Boolean);
            return { markdown: parts.join('\n\n'), hit };
        }

        return null;
    }

    resolveJsApi(
        filePath: string,
        jsText: string,
        line: number,
        character: number,
    ): { entry: ApiEntry; hit: JsCursorHit } | null {
        const parsed = this.files.get(filePath) || parseJsFile(filePath, jsText);
        const hit = analyzeJsCursor(jsText, line, character, parsed.qiDestructured);
        if (!hit) return null;
        const entry = this.apiDocs.get(hit.apiKey);
        if (!entry) return null;
        return { entry, hit };
    }
}
