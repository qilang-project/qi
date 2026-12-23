import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const here = path.dirname(fileURLToPath(import.meta.url));
const extRoot = path.resolve(here, '..');

const {
    QiuiWorkspaceIndex,
    parseJsFile,
    parseQiuiDts,
    analyzeHtmlCursor,
    analyzeJsCursor,
} = require(path.join(extRoot, 'out', 'qiuiIndex.js'));

const dtsPath = path.join(extRoot, 'types', 'qiui.d.ts');
assert.ok(fs.existsSync(dtsPath), 'types/qiui.d.ts should exist');

// 1. Parse qiui.d.ts
const dtsContent = fs.readFileSync(dtsPath, 'utf8');
const apiMap = parseQiuiDts(dtsPath, dtsContent);
assert.ok(apiMap.has('Qi.define'), 'Qi.define parsed from qiui.d.ts');
assert.ok(apiMap.has('Qi.scope'), 'Qi.scope parsed from qiui.d.ts');
assert.ok(apiMap.has('Qi.createRouter'), 'Qi.createRouter parsed from qiui.d.ts');
assert.ok(apiMap.has('Qi.compressImage'), 'Qi.compressImage parsed from qiui.d.ts');
assert.ok(apiMap.has('Qi.ai.createChatSession'), 'Qi.ai.createChatSession parsed from qiui.d.ts');
assert.ok(apiMap.has('Qi.theme.toggle'), 'Qi.theme.toggle parsed from qiui.d.ts');
assert.ok(apiMap.has('tag:qi-agent-message'), 'built-in <qi-agent-message> parsed from qiui.d.ts');
console.log('✓ 1. parseQiuiDts:', apiMap.size, 'entries');

// 2. Analyze JS cursor hits (Qi.*, Qi.ai.*, destructured)
const sampleJs = [
    'const { define, html, ai, theme } = window.Qi;',
    'define("qi-demo", () => html`<div />`);',
    'const s = Qi.ai.createChatSession({ url: "/api/chat" });',
    'ai.createChatSession({ url: "/api/chat" });',
    'theme.toggle();',
].join('\n');
const parsedSample = parseJsFile('/tmp/sample.js', sampleJs);
assert.equal(parsedSample.components.length, 1);
assert.equal(parsedSample.components[0].tagName, 'qi-demo');

assert.equal(analyzeJsCursor(sampleJs, 1, 2, parsedSample.qiDestructured)?.apiKey, 'Qi.define');
assert.equal(analyzeJsCursor(sampleJs, 2, 20, parsedSample.qiDestructured)?.apiKey, 'Qi.ai.createChatSession');
assert.equal(analyzeJsCursor(sampleJs, 3, 6, parsedSample.qiDestructured)?.apiKey, 'Qi.ai.createChatSession');
assert.equal(analyzeJsCursor(sampleJs, 4, 8, parsedSample.qiDestructured)?.apiKey, 'Qi.theme.toggle');
console.log('✓ 2. analyzeJsCursor (direct + nested + destructured)');

// 3. Real end-to-end test on 智投管家/web/ if present
const zhitouRoot = path.resolve(extRoot, '..', '..', '..', 'qilang-projects', '智投管家');
if (fs.existsSync(path.join(zhitouRoot, 'web', 'index.html'))) {
    const idx = new QiuiWorkspaceIndex(dtsPath);
    idx.scanWorkspace(zhitouRoot);

    const htmlPath = path.join(zhitouRoot, 'web', 'index.html');
    const html = fs.readFileSync(htmlPath, 'utf8');
    const lines = html.split('\n');

    const findPos = (needle, tokenInNeedle = needle) => {
        for (let ln = 0; ln < lines.length; ln++) {
            const col = lines[ln].indexOf(needle);
            if (col >= 0) {
                const sub = needle.indexOf(tokenInNeedle);
                return { line: ln, col: col + Math.max(0, sub) + 1 };
            }
        }
        throw new Error(`Pattern not found in zhitou index.html: ${needle}`);
    };

    // 3a. q-scope="zhitouApp" -> web/main.js
    {
        const p = findPos('q-scope="zhitouApp"', 'zhitouApp');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'q-scope="zhitouApp" should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'main.js')));
        const hover = idx.resolveHtmlHover(htmlPath, html, p.line, p.col);
        assert.ok(hover && hover.markdown.includes("Qi.scope('zhitouApp')"));
        console.log('✓ 3a. q-scope="zhitouApp" ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3b. q-component="price-chart" -> web/components/price-chart.js
    {
        const p = findPos('q-component="price-chart"', 'price-chart');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'q-component="price-chart" should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'components', 'price-chart.js')));
        const hover = idx.resolveHtmlHover(htmlPath, html, p.line, p.col);
        assert.ok(hover && hover.markdown.includes('price-chart') && hover.markdown.includes(':series'));
        console.log('✓ 3b. q-component="price-chart" ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3c. :series prop on q-component="price-chart" -> props.series inside price-chart.js
    {
        const p = findPos('q-component="price-chart" :series="', ':series');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, ':series on q-component="price-chart" should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'components', 'price-chart.js')));
        console.log('✓ 3c. q-component="price-chart" :series ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3d. q-component="graph-svg" -> web/components/graph-svg.js
    {
        const p = findPos('q-component="graph-svg"', 'graph-svg');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'q-component="graph-svg" should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'components', 'graph-svg.js')));
        console.log('✓ 3d. q-component="graph-svg" ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3e. <qi-agent-message> (built-in) -> types/qiui.d.ts
    {
        const p = findPos('<qi-agent-message', 'qi-agent-message');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, '<qi-agent-message> should resolve to qiui.d.ts');
        assert.ok(def.location.filePath.endsWith('qiui.d.ts'));
        console.log('✓ 3e. <qi-agent-message> ->', path.basename(def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3f. @click="openAssetDetail(h.asset)" -> web/modules/asset-detail.js
    {
        const p = findPos('openAssetDetail(h.asset)', 'openAssetDetail');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'openAssetDetail in @click should resolve');
        assert.ok(def.location.filePath.includes(path.join('web', 'modules')) || def.location.filePath.endsWith('main.js'));
        const hover = idx.resolveHtmlHover(htmlPath, html, p.line, p.col);
        assert.ok(hover && hover.markdown.includes('openAssetDetail'));
        console.log('✓ 3f. @click="openAssetDetail(...)" ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3g. @click="askAdvisorAbout(item)" -> web/modules/advisor.js
    {
        const p = findPos('askAdvisorAbout(item)', 'askAdvisorAbout');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'askAdvisorAbout in @click should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'modules', 'advisor.js')));
        console.log('✓ 3g. @click="askAdvisorAbout(...)" ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3h. activityLogs(...) -> web/modules/logs.js
    {
        const p = findPos('activityLogs(', 'activityLogs');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'activityLogs should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'modules', 'logs.js')));
        console.log('✓ 3h. activityLogs() ->', path.relative(zhitouRoot, def.location.filePath) + ':' + (def.location.line + 1));
    }

    // 3i. src="/static/main.js?v=11" -> web/main.js
    {
        const p = findPos('/static/main.js', '/static/main.js');
        const def = idx.resolveHtmlDefinition(htmlPath, html, p.line, p.col);
        assert.ok(def, 'src="/static/main.js" should resolve');
        assert.ok(def.location.filePath.endsWith(path.join('web', 'main.js')));
        console.log('✓ 3i. src="/static/main.js" ->', path.relative(zhitouRoot, def.location.filePath));
    }

    // 3j. JS API jump inside web/modules/advisor.js (`Qi.ai.createChatSession`)
    {
        const advPath = path.join(zhitouRoot, 'web', 'modules', 'advisor.js');
        const advJs = fs.readFileSync(advPath, 'utf8');
        const advLines = advJs.split('\n');
        const ln = advLines.findIndex((l) => l.includes('createChatSession'));
        assert.ok(ln >= 0, 'advisor.js should call createChatSession');
        const col = advLines[ln].indexOf('createChatSession') + 2;
        const hit = idx.resolveJsApi(advPath, advJs, ln, col);
        assert.ok(hit, 'Qi.ai.createChatSession in advisor.js should resolve to qiui.d.ts');
        assert.equal(hit.entry.key, 'Qi.ai.createChatSession');
        assert.ok(hit.entry.doc.length > 0);
        console.log('✓ 3j. advisor.js Qi.ai.createChatSession ->', path.basename(hit.entry.location.filePath) + ':' + (hit.entry.location.line + 1));
    }
}

console.log('\nALL QIUI EDITOR INDEX TESTS PASSED!');
