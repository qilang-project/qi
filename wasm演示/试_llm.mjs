// 在 node 里起一台本地模拟 OpenAI 兼容服务器，端到端对拍 标准库.大模型 与 标准库.HTTP流
// 的原生 vs WASM 行为（覆盖：对话 / 多轮 / 工具调用 / 流式 SSE / 可靠流 v2 / 嵌入与相似度 / 环境变量）。
//
// 用法：node 试_llm.mjs <程序.wasm | 程序.qi> [端口]
import { spawn, execFileSync } from 'node:child_process';
import { readFileSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { runQiWasm } from './wasi-shim.js';

const PORT = Number(process.argv[3] || 41589);

const SERVER_SRC = `
  const http = require('node:http');
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (c) => (body += c));
    req.on('end', () => {
      let data = {};
      try { data = JSON.parse(body || '{}'); } catch {}
      if (req.url === '/v1/embeddings') {
        const text = String(data.input || '');
        const vec = text.includes('猫') ? [1.0, 0.0, 0.0]
          : text.includes('狗') ? [0.8, 0.6, 0.0]
          : [0.0, 0.0, 1.0];
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ data: [{ embedding: vec }] }));
        return;
      }
      if (req.url === '/v1/chat/completions') {
        const msgs = Array.isArray(data.messages) ? data.messages : [];
        const last = msgs[msgs.length - 1] || {};
        const prompt = String(last.content || '');
        if (data.stream) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8' });
          const chunks = ['你好', '，', 'WASM大模型！'];
          for (const piece of chunks) {
            res.write('data: ' + JSON.stringify({ choices: [{ delta: { content: piece }, finish_reason: null }] }) + '\\n\\n');
          }
          res.write('data: ' + JSON.stringify({
            choices: [{ delta: {}, finish_reason: 'stop' }],
            usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 }
          }) + '\\n\\n');
          res.write('data: [DONE]\\n\\n');
          res.end();
          return;
        }
        if (Array.isArray(data.tools) && data.tools.length > 0 && last.role !== 'tool') {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({
            choices: [{
              message: {
                role: 'assistant',
                content: '',
                tool_calls: [{
                  id: 'call_wasm_1',
                  type: 'function',
                  function: { name: data.tools[0].function.name, arguments: JSON.stringify({ 城市: '成都' }) }
                }]
              }
            }],
            usage: { prompt_tokens: 12, completion_tokens: 6, total_tokens: 18 }
          }));
          return;
        }
        const reply = last.role === 'tool'
          ? '工具结果已收到:' + prompt
          : '回声:' + prompt + '(轮数=' + msgs.length + ')';
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({
          choices: [{ message: { role: 'assistant', content: reply } }],
          usage: { prompt_tokens: 10, completion_tokens: 4, total_tokens: 14 }
        }));
        return;
      }
      res.writeHead(404, { 'Content-Type': 'text/plain' });
      res.end('not found');
    });
  });
  server.listen(${PORT}, '127.0.0.1', () => process.stdout.write('READY\\n'));
`;

const server = spawn(process.execPath, ['-e', SERVER_SRC], { stdio: ['ignore', 'pipe', 'inherit'] });
await new Promise((resolve, reject) => {
  server.stdout.on('data', (d) => { if (String(d).includes('READY')) resolve(); });
  server.on('exit', (code) => reject(new Error(`mock llm server exited early: ${code}`)));
  setTimeout(() => reject(new Error('mock llm server did not come up in 5s')), 5000);
});

globalThis.XMLHttpRequest = class {
  open(method, url) { this._method = method; this._url = url; this._headers = []; this._respHeaders = ''; }
  setRequestHeader(k, v) { this._headers.push('-H', `${k}: ${v}`); }
  getAllResponseHeaders() { return this._respHeaders; }
  send(body) {
    const dump = join(tmpdir(), `qi-llm-hdr-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2)}`);
    const args = ['-s', '-X', this._method, ...this._headers, '-D', dump, '-w', '\n__STATUS__%{http_code}'];
    if (body) args.push('--data-binary', body);
    args.push(this._url);
    const out = execFileSync('curl', args, { maxBuffer: 64 * 1024 * 1024, timeout: 10000 }).toString();
    const i = out.lastIndexOf('\n__STATUS__');
    this.responseText = out.slice(0, i);
    this.status = parseInt(out.slice(i + 11), 10);
    try {
      this._respHeaders = readFileSync(dump, 'utf8').split(/\r?\n/).slice(1).join('\r\n');
      unlinkSync(dump);
    } catch { this._respHeaders = ''; }
  }
};

const env = {
  QI_WASM_LLM_ENDPOINT: `http://127.0.0.1:${PORT}/v1`,
  QI_WASM_LLM_KEY: 'test-key-wasm',
};

let code = 1;
try {
  const target = process.argv[2];
  if (target.endsWith('.qi')) {
    const qi = process.env.QI || 'qi';
    const out = execFileSync(qi, ['run', target], {
      stdio: ['ignore', 'pipe', 'inherit'],
      timeout: 60000,
      env: { ...process.env, ...env },
    });
    process.stdout.write(out);
    code = 0;
  } else {
    const chunks = [];
    code = await runQiWasm(readFileSync(target), (s) => chunks.push(s), { env });
    process.stdout.write(chunks.join(''));
  }
} finally {
  server.kill();
}
process.exit(code);
