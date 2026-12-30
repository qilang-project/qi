// 浏览器 Web Worker 运行器：在 Worker 里执行 Qi wasm32-wasip1 模块。
// 放在 Worker 里后，标准库.HTTP 和 标准库.大模型 可以通过同步 XMLHttpRequest
// 正常发起网络请求，且完全不阻塞页面主线程。
import { runQiWasm } from './wasi-shim.js';

self.onmessage = async (ev) => {
  const { wasmBytes, env, args, files } = ev.data || {};
  try {
    const code = await runQiWasm(
      wasmBytes,
      (text, fd) => self.postMessage({ type: 'write', text, fd }),
      { env, args, files },
    );
    self.postMessage({ type: 'done', code });
  } catch (err) {
    self.postMessage({ type: 'error', message: err && err.message ? err.message : String(err) });
  }
};
