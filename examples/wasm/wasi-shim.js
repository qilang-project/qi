// 浏览器 / 边缘宿主运行 qi wasm32-wasip1 模块的完整 WASI Preview 1 + qi_host 桥接实现。
//
// 能力清单：
//   - 标准流：fd_write（stdout/stderr UTF-8 行缓冲）、fd_read（可选 stdin 文本）
//   - 内存虚拟文件系统（MemFS）：预打开 `.` (fd=3) 与 `/tmp` (fd=4)，完整支持
//     文件读写/追加/seek/截断/删除/重命名与目录创建/列举/删除，浏览器里可直接跑
//     `标准库.文件`、`标准库.配置`、`qi-kv`、`qi-graph`
//   - 进程与环境：proc_exit / args_* / environ_*
//   - 时钟与随机：clock_time_get / clock_res_get / random_get
//   - 睡眠：poll_oneoff 在 Worker/Node 优先走 Atomics.wait（0% CPU），主线程退化忙等
//   - 网络桥接：qi_host（HTTP 与大模型同步桥接，Worker 中使用同步 XHR）
//   - Reactor 库加载器：loadQiWasmLib 支持 `qi --target wasm compile --lib` 导出的库模块
//
// 标识符一律英文（遵循仓库规范），注释与错误消息用中文。

const ERRNO_SUCCESS = 0;
const ERRNO_BADF = 8;
const ERRNO_EXIST = 20;
const ERRNO_INVAL = 28;
const ERRNO_ISDIR = 31;
const ERRNO_NOENT = 44;
const ERRNO_NOSYS = 52;
const ERRNO_NOTDIR = 54;
const ERRNO_NOTEMPTY = 55;
const ERRNO_NOTSUP = 58;

const FILETYPE_CHARACTER_DEVICE = 2;
const FILETYPE_DIRECTORY = 3;
const FILETYPE_REGULAR_FILE = 4;

const OFLAGS_CREAT = 1;
const OFLAGS_DIRECTORY = 2;
const OFLAGS_EXCL = 4;
const OFLAGS_TRUNC = 8;

const FDFLAGS_APPEND = 1;

const CLOCK_REALTIME = 0;
const CLOCK_MONOTONIC = 1;
const EVENTTYPE_CLOCK = 0;

function normalizePath(base, rel) {
  const raw = rel.startsWith('/') ? rel : (base === '/' ? `/${rel}` : `${base}/${rel}`);
  const parts = [];
  for (const seg of raw.split('/')) {
    if (!seg || seg === '.') continue;
    if (seg === '..') {
      if (parts.length > 0) parts.pop();
    } else {
      parts.push(seg);
    }
  }
  return '/' + parts.join('/');
}

function parentDir(p) {
  if (p === '/') return '/';
  const i = p.lastIndexOf('/');
  return i <= 0 ? '/' : p.slice(0, i);
}

/**
 * 内存虚拟文件系统：同时支持文件（Uint8Array）和目录树。
 */
export class MemFS {
  constructor(initialFiles = {}) {
    this.dirs = new Set(['/', '/tmp']);
    this.files = new Map();
    this.inodes = new Map([['/', 1n], ['/tmp', 2n]]);
    this.mtimes = new Map([['/', BigInt(Date.now()) * 1000000n], ['/tmp', BigInt(Date.now()) * 1000000n]]);
    this.nextIno = 3n;
    const enc = new TextEncoder();
    for (const [k, v] of Object.entries(initialFiles)) {
      const full = normalizePath('/', k);
      this.mkdirp(parentDir(full));
      const data = v instanceof Uint8Array ? v.slice() : enc.encode(String(v));
      this.files.set(full, data);
      this._touch(full);
    }
  }

  _touch(path) {
    if (!this.inodes.has(path)) this.inodes.set(path, this.nextIno++);
    this.mtimes.set(path, BigInt(Date.now()) * 1000000n);
  }

  mkdirp(dir) {
    const norm = normalizePath('/', dir);
    let cur = '';
    for (const seg of norm.split('/')) {
      if (!seg) continue;
      cur += '/' + seg;
      if (!this.dirs.has(cur)) {
        this.dirs.add(cur);
        this._touch(cur);
      }
    }
  }

  exists(path) {
    return this.dirs.has(path) || this.files.has(path);
  }

  isDir(path) {
    return this.dirs.has(path);
  }

  isFile(path) {
    return this.files.has(path);
  }

  listDir(dir) {
    const prefix = dir === '/' ? '/' : `${dir}/`;
    const entries = [];
    for (const d of this.dirs) {
      if (d === '/' || !d.startsWith(prefix)) continue;
      const rest = d.slice(prefix.length);
      if (rest && !rest.includes('/')) {
        entries.push({ name: rest, path: d, type: FILETYPE_DIRECTORY, ino: this.inodes.get(d) || 1n });
      }
    }
    for (const f of this.files.keys()) {
      if (!f.startsWith(prefix)) continue;
      const rest = f.slice(prefix.length);
      if (rest && !rest.includes('/')) {
        entries.push({ name: rest, path: f, type: FILETYPE_REGULAR_FILE, ino: this.inodes.get(f) || 1n });
      }
    }
    entries.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    return entries;
  }

  /** 读取文本文件（方便宿主校验）。 */
  readText(path) {
    const data = this.files.get(normalizePath('/', path));
    return data ? new TextDecoder().decode(data) : null;
  }
}

function sleepMs(ms) {
  if (ms <= 0) return;
  if (typeof SharedArrayBuffer !== 'undefined' && typeof Atomics !== 'undefined' && typeof Atomics.wait === 'function') {
    try {
      const sab = new Int32Array(new SharedArrayBuffer(4));
      Atomics.wait(sab, 0, 0, ms);
      return;
    } catch {
      // 浏览器主线程禁止 Atomics.wait，回退忙等
    }
  }
  const deadline = performance.now() + ms;
  while (performance.now() < deadline) { /* 主线程回退忙等 */ }
}

/**
 * 造一套 WASI Preview 1 + qi_host 导入。
 * @param {() => WebAssembly.Memory} getMemory  实例化之后才有 memory，所以延迟取
 * @param {(text: string, fd: number) => void} onWrite  stdout/stderr 文本回调
 * @param {(code: number) => void} [onExit]  proc_exit 回调（默认抛异常终止执行）
 * @param {{ env?: Record<string, string>, args?: string[], files?: Record<string, string | Uint8Array>, fs?: MemFS, stdin?: string }} [options]
 */
export function makeWasi(getMemory, onWrite, onExit, options = {}) {
  const decoder = new TextDecoder('utf-8');
  const encoder = new TextEncoder();
  const view = () => new DataView(getMemory().buffer);
  const bytes = () => new Uint8Array(getMemory().buffer);

  const memfs = options.fs instanceof MemFS ? options.fs : new MemFS(options.files || {});
  const stdinBytes = options.stdin ? encoder.encode(options.stdin) : new Uint8Array(0);
  let stdinOffset = 0;

  // fd 表：3 -> "." (映射到 MemFS "/")，4 -> "/tmp" (映射到 MemFS "/tmp")
  const preopens = new Map([
    [3, { guestName: '.', path: '/' }],
    [4, { guestName: '/tmp', path: '/tmp' }],
  ]);
  const openFds = new Map([
    [3, { path: '/', isDir: true, offset: 0, append: false, preopen: true }],
    [4, { path: '/tmp', isDir: true, offset: 0, append: false, preopen: true }],
  ]);
  let nextFd = 5;

  const envEntries = Object.entries(options.env || {}).map(([k, v]) => encoder.encode(`${k}=${v}\0`));
  const envBufSize = envEntries.reduce((n, b) => n + b.length, 0);
  const argEntries = (options.args && options.args.length > 0 ? options.args : ['qi.wasm'])
    .map((a) => encoder.encode(`${a}\0`));
  const argBufSize = argEntries.reduce((n, b) => n + b.length, 0);

  // 每个 fd 各自攒半行：一次 fd_write 可能只送来半个 UTF-8 字符或半行
  const pending = { 1: [], 2: [] };
  function flushFd(fd, force) {
    const chunks = pending[fd];
    if (!chunks || chunks.length === 0) return;
    const total = chunks.reduce((n, c) => n + c.length, 0);
    const flat = new Uint8Array(total);
    let off = 0;
    for (const c of chunks) { flat.set(c, off); off += c.length; }
    let cut = flat.length;
    if (!force) {
      cut = flat.lastIndexOf(10) + 1;
      if (cut === 0) return;
    }
    onWrite(decoder.decode(flat.subarray(0, cut)), fd);
    pending[fd] = cut < flat.length ? [flat.slice(cut)] : [];
  }

  function writeFilestat(statPtr, path) {
    const dv = view();
    const isDir = memfs.isDir(path);
    const size = isDir ? 0n : BigInt((memfs.files.get(path) || new Uint8Array(0)).length);
    const ino = memfs.inodes.get(path) || 1n;
    const mtime = memfs.mtimes.get(path) || 0n;
    dv.setBigUint64(statPtr + 0, 1n, true);      // dev
    dv.setBigUint64(statPtr + 8, ino, true);     // ino
    dv.setUint8(statPtr + 16, isDir ? FILETYPE_DIRECTORY : FILETYPE_REGULAR_FILE);
    dv.setBigUint64(statPtr + 24, 1n, true);     // nlink
    dv.setBigUint64(statPtr + 32, size, true);   // size
    dv.setBigUint64(statPtr + 40, mtime, true);  // atim
    dv.setBigUint64(statPtr + 48, mtime, true);  // mtim
    dv.setBigUint64(statPtr + 56, mtime, true);  // ctim
  }

  function resolveDirPath(dirfd, pathPtr, pathLen) {
    const dirEntry = openFds.get(dirfd);
    if (!dirEntry || !dirEntry.isDir) return null;
    const rel = decoder.decode(bytes().subarray(pathPtr, pathPtr + pathLen));
    return normalizePath(dirEntry.path, rel);
  }

  function readFromFile(data, offset, iovsPtr, iovsLen, nreadPtr) {
    const dv = view();
    const mem = bytes();
    let total = 0;
    let cur = offset;
    for (let i = 0; i < iovsLen; i++) {
      const base = dv.getUint32(iovsPtr + i * 8, true);
      const len = dv.getUint32(iovsPtr + i * 8 + 4, true);
      const avail = Math.max(0, data.length - cur);
      const n = Math.min(len, avail);
      if (n > 0) {
        mem.set(data.subarray(cur, cur + n), base);
        cur += n;
        total += n;
      }
    }
    dv.setUint32(nreadPtr, total, true);
    return total;
  }

  function writeToFile(path, offset, iovsPtr, iovsLen, nwrittenPtr) {
    const dv = view();
    const mem = bytes();
    let chunks = [];
    let written = 0;
    for (let i = 0; i < iovsLen; i++) {
      const base = dv.getUint32(iovsPtr + i * 8, true);
      const len = dv.getUint32(iovsPtr + i * 8 + 4, true);
      chunks.push(mem.slice(base, base + len));
      written += len;
    }
    const oldData = memfs.files.get(path) || new Uint8Array(0);
    const needed = offset + written;
    const next = needed > oldData.length ? new Uint8Array(needed) : oldData.slice();
    if (needed > oldData.length) next.set(oldData, 0);
    let pos = offset;
    for (const c of chunks) {
      next.set(c, pos);
      pos += c.length;
    }
    memfs.files.set(path, next);
    memfs._touch(path);
    dv.setUint32(nwrittenPtr, written, true);
    return written;
  }

  class ExitSignal extends Error {
    constructor(code) { super(`进程退出，代码 ${code}`); this.code = code; }
  }

  const wasi = {
    fd_write(fd, iovsPtr, iovsLen, nwrittenPtr) {
      if (fd === 1 || fd === 2) {
        const dv = view();
        const mem = bytes();
        let written = 0;
        for (let i = 0; i < iovsLen; i++) {
          const base = dv.getUint32(iovsPtr + i * 8, true);
          const len = dv.getUint32(iovsPtr + i * 8 + 4, true);
          pending[fd].push(mem.slice(base, base + len));
          written += len;
        }
        dv.setUint32(nwrittenPtr, written, true);
        flushFd(fd, false);
        return ERRNO_SUCCESS;
      }
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      const curData = memfs.files.get(entry.path) || new Uint8Array(0);
      if (entry.append) entry.offset = curData.length;
      const written = writeToFile(entry.path, entry.offset, iovsPtr, iovsLen, nwrittenPtr);
      entry.offset += written;
      return ERRNO_SUCCESS;
    },
    fd_pwrite(fd, iovsPtr, iovsLen, offset, nwrittenPtr) {
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      writeToFile(entry.path, Number(offset), iovsPtr, iovsLen, nwrittenPtr);
      return ERRNO_SUCCESS;
    },
    fd_read(fd, iovsPtr, iovsLen, nreadPtr) {
      if (fd === 0) {
        const n = readFromFile(stdinBytes, stdinOffset, iovsPtr, iovsLen, nreadPtr);
        stdinOffset += n;
        return ERRNO_SUCCESS;
      }
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      const data = memfs.files.get(entry.path) || new Uint8Array(0);
      const n = readFromFile(data, entry.offset, iovsPtr, iovsLen, nreadPtr);
      entry.offset += n;
      return ERRNO_SUCCESS;
    },
    fd_pread(fd, iovsPtr, iovsLen, offset, nreadPtr) {
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      const data = memfs.files.get(entry.path) || new Uint8Array(0);
      readFromFile(data, Number(offset), iovsPtr, iovsLen, nreadPtr);
      return ERRNO_SUCCESS;
    },
    fd_close(fd) {
      if (fd <= 2) return ERRNO_SUCCESS;
      const entry = openFds.get(fd);
      if (!entry) return ERRNO_BADF;
      if (!entry.preopen) openFds.delete(fd);
      return ERRNO_SUCCESS;
    },
    fd_seek(fd, offsetBigInt, whence, newOffsetPtr) {
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) {
        view().setBigUint64(newOffsetPtr, 0n, true);
        return ERRNO_BADF;
      }
      const data = memfs.files.get(entry.path) || new Uint8Array(0);
      const delta = Number(offsetBigInt);
      let next;
      if (whence === 0) next = delta;
      else if (whence === 1) next = entry.offset + delta;
      else if (whence === 2) next = data.length + delta;
      else return ERRNO_INVAL;
      if (next < 0) return ERRNO_INVAL;
      entry.offset = next;
      view().setBigUint64(newOffsetPtr, BigInt(next), true);
      return ERRNO_SUCCESS;
    },
    fd_tell(fd, offsetPtr) {
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      view().setBigUint64(offsetPtr, BigInt(entry.offset), true);
      return ERRNO_SUCCESS;
    },
    fd_sync() { return ERRNO_SUCCESS; },
    fd_datasync() { return ERRNO_SUCCESS; },
    fd_advise() { return ERRNO_SUCCESS; },
    fd_allocate(fd, offset, len) {
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      const need = Number(offset + len);
      const cur = memfs.files.get(entry.path) || new Uint8Array(0);
      if (need > cur.length) {
        const next = new Uint8Array(need);
        next.set(cur, 0);
        memfs.files.set(entry.path, next);
      }
      return ERRNO_SUCCESS;
    },
    fd_fdstat_get(fd, statPtr) {
      const dv = view();
      if (fd <= 2) {
        dv.setUint8(statPtr, FILETYPE_CHARACTER_DEVICE);
        dv.setUint16(statPtr + 2, 0, true);
        dv.setBigUint64(statPtr + 8, 0xffffffffffffffffn, true);
        dv.setBigUint64(statPtr + 16, 0xffffffffffffffffn, true);
        return ERRNO_SUCCESS;
      }
      const entry = openFds.get(fd);
      if (!entry) return ERRNO_BADF;
      dv.setUint8(statPtr, entry.isDir ? FILETYPE_DIRECTORY : FILETYPE_REGULAR_FILE);
      dv.setUint16(statPtr + 2, entry.append ? FDFLAGS_APPEND : 0, true);
      dv.setBigUint64(statPtr + 8, 0xffffffffffffffffn, true);
      dv.setBigUint64(statPtr + 16, 0xffffffffffffffffn, true);
      return ERRNO_SUCCESS;
    },
    fd_fdstat_set_flags(fd, flags) {
      const entry = openFds.get(fd);
      if (entry) entry.append = (flags & FDFLAGS_APPEND) !== 0;
      return ERRNO_SUCCESS;
    },
    fd_fdstat_set_rights() { return ERRNO_SUCCESS; },
    fd_prestat_get(fd, bufPtr) {
      const pre = preopens.get(fd);
      if (!pre) return ERRNO_BADF;
      const dv = view();
      const nameBytes = encoder.encode(pre.guestName);
      dv.setUint8(bufPtr, 0); // preopentype::dir
      dv.setUint32(bufPtr + 4, nameBytes.length, true);
      return ERRNO_SUCCESS;
    },
    fd_prestat_dir_name(fd, pathPtr, pathLen) {
      const pre = preopens.get(fd);
      if (!pre) return ERRNO_BADF;
      const nameBytes = encoder.encode(pre.guestName);
      bytes().set(nameBytes.subarray(0, pathLen), pathPtr);
      return ERRNO_SUCCESS;
    },
    fd_filestat_get(fd, statPtr) {
      const entry = openFds.get(fd);
      if (!entry) return ERRNO_BADF;
      if (!memfs.exists(entry.path)) return ERRNO_NOENT;
      writeFilestat(statPtr, entry.path);
      return ERRNO_SUCCESS;
    },
    fd_filestat_set_size(fd, sizeBig) {
      const entry = openFds.get(fd);
      if (!entry || entry.isDir) return ERRNO_BADF;
      const size = Number(sizeBig);
      const cur = memfs.files.get(entry.path) || new Uint8Array(0);
      const next = new Uint8Array(size);
      next.set(cur.subarray(0, Math.min(cur.length, size)), 0);
      memfs.files.set(entry.path, next);
      memfs._touch(entry.path);
      return ERRNO_SUCCESS;
    },
    fd_filestat_set_times() { return ERRNO_SUCCESS; },
    fd_readdir(fd, bufPtr, bufLen, cookieBig, bufusedPtr) {
      const entry = openFds.get(fd);
      if (!entry || !entry.isDir) return ERRNO_BADF;
      const items = memfs.listDir(entry.path);
      const start = Number(cookieBig);
      const dv = view();
      const mem = bytes();
      let off = 0;
      for (let idx = start; idx < items.length; idx++) {
        const item = items[idx];
        const nameBytes = encoder.encode(item.name);
        const recSize = 24 + nameBytes.length;
        if (off + 24 > bufLen) break;
        dv.setBigUint64(bufPtr + off + 0, BigInt(idx + 1), true); // d_next
        dv.setBigUint64(bufPtr + off + 8, item.ino, true);        // d_ino
        dv.setUint32(bufPtr + off + 16, nameBytes.length, true);  // d_namlen
        dv.setUint8(bufPtr + off + 20, item.type);                // d_type
        if (off + recSize > bufLen) {
          const copyLen = bufLen - (off + 24);
          mem.set(nameBytes.subarray(0, copyLen), bufPtr + off + 24);
          off = bufLen;
          break;
        }
        mem.set(nameBytes, bufPtr + off + 24);
        off += recSize;
      }
      dv.setUint32(bufusedPtr, off, true);
      return ERRNO_SUCCESS;
    },
    path_open(dirfd, _dirflags, pathPtr, pathLen, oflags, _fsRightsBase, _fsRightsInh, fdflags, openedFdPtr) {
      const full = resolveDirPath(dirfd, pathPtr, pathLen);
      if (!full) return ERRNO_BADF;
      const wantDir = (oflags & OFLAGS_DIRECTORY) !== 0;
      const creat = (oflags & OFLAGS_CREAT) !== 0;
      const excl = (oflags & OFLAGS_EXCL) !== 0;
      const trunc = (oflags & OFLAGS_TRUNC) !== 0;
      const exists = memfs.exists(full);

      if (exists && creat && excl) return ERRNO_EXIST;
      if (memfs.isDir(full)) {
        if (!wantDir && (creat || trunc)) return ERRNO_ISDIR;
        const fd = nextFd++;
        openFds.set(fd, { path: full, isDir: true, offset: 0, append: false, preopen: false });
        view().setUint32(openedFdPtr, fd, true);
        return ERRNO_SUCCESS;
      }
      if (wantDir) {
        return exists ? ERRNO_NOTDIR : ERRNO_NOENT;
      }
      if (!exists) {
        if (!creat) return ERRNO_NOENT;
        const par = parentDir(full);
        if (!memfs.isDir(par)) return ERRNO_NOENT;
        memfs.files.set(full, new Uint8Array(0));
        memfs._touch(full);
      } else if (trunc) {
        memfs.files.set(full, new Uint8Array(0));
        memfs._touch(full);
      }
      const fd = nextFd++;
      openFds.set(fd, {
        path: full,
        isDir: false,
        offset: 0,
        append: (fdflags & FDFLAGS_APPEND) !== 0,
        preopen: false,
      });
      view().setUint32(openedFdPtr, fd, true);
      return ERRNO_SUCCESS;
    },
    path_filestat_get(dirfd, _flags, pathPtr, pathLen, statPtr) {
      const full = resolveDirPath(dirfd, pathPtr, pathLen);
      if (!full) return ERRNO_BADF;
      if (!memfs.exists(full)) return ERRNO_NOENT;
      writeFilestat(statPtr, full);
      return ERRNO_SUCCESS;
    },
    path_filestat_set_times() { return ERRNO_SUCCESS; },
    path_create_directory(dirfd, pathPtr, pathLen) {
      const full = resolveDirPath(dirfd, pathPtr, pathLen);
      if (!full) return ERRNO_BADF;
      if (memfs.exists(full)) return ERRNO_EXIST;
      const par = parentDir(full);
      if (!memfs.isDir(par)) return ERRNO_NOENT;
      memfs.dirs.add(full);
      memfs._touch(full);
      return ERRNO_SUCCESS;
    },
    path_unlink_file(dirfd, pathPtr, pathLen) {
      const full = resolveDirPath(dirfd, pathPtr, pathLen);
      if (!full) return ERRNO_BADF;
      if (memfs.isDir(full)) return ERRNO_ISDIR;
      if (!memfs.files.has(full)) return ERRNO_NOENT;
      memfs.files.delete(full);
      return ERRNO_SUCCESS;
    },
    path_remove_directory(dirfd, pathPtr, pathLen) {
      const full = resolveDirPath(dirfd, pathPtr, pathLen);
      if (!full) return ERRNO_BADF;
      if (memfs.isFile(full)) return ERRNO_NOTDIR;
      if (!memfs.dirs.has(full)) return ERRNO_NOENT;
      if (memfs.listDir(full).length > 0) return ERRNO_NOTEMPTY;
      memfs.dirs.delete(full);
      return ERRNO_SUCCESS;
    },
    path_rename(oldFd, oldPathPtr, oldPathLen, newFd, newPathPtr, newPathLen) {
      const oldFull = resolveDirPath(oldFd, oldPathPtr, oldPathLen);
      const newFull = resolveDirPath(newFd, newPathPtr, newPathLen);
      if (!oldFull || !newFull) return ERRNO_BADF;
      if (!memfs.exists(oldFull)) return ERRNO_NOENT;
      if (!memfs.isDir(parentDir(newFull))) return ERRNO_NOENT;
      if (memfs.isFile(oldFull)) {
        memfs.files.set(newFull, memfs.files.get(oldFull));
        memfs.files.delete(oldFull);
        memfs._touch(newFull);
        return ERRNO_SUCCESS;
      }
      const oldPrefix = `${oldFull}/`;
      const newDirs = [];
      for (const d of memfs.dirs) {
        if (d === oldFull || d.startsWith(oldPrefix)) newDirs.push(d);
      }
      for (const d of newDirs) {
        memfs.dirs.delete(d);
        const mapped = newFull + d.slice(oldFull.length);
        memfs.dirs.add(mapped);
        memfs._touch(mapped);
      }
      const movedFiles = [];
      for (const [f, data] of memfs.files.entries()) {
        if (f.startsWith(oldPrefix)) movedFiles.push([f, data]);
      }
      for (const [f, data] of movedFiles) {
        memfs.files.delete(f);
        const mapped = newFull + f.slice(oldFull.length);
        memfs.files.set(mapped, data);
        memfs._touch(mapped);
      }
      return ERRNO_SUCCESS;
    },
    path_readlink() { return ERRNO_INVAL; },
    path_symlink() { return ERRNO_NOTSUP; },
    path_link() { return ERRNO_NOTSUP; },

    environ_sizes_get(countPtr, bufSizePtr) {
      const dv = view();
      dv.setUint32(countPtr, envEntries.length, true);
      dv.setUint32(bufSizePtr, envBufSize, true);
      return ERRNO_SUCCESS;
    },
    environ_get(environPtr, environBufPtr) {
      const dv = view();
      const mem = bytes();
      let off = environBufPtr;
      for (let i = 0; i < envEntries.length; i++) {
        dv.setUint32(environPtr + i * 4, off, true);
        mem.set(envEntries[i], off);
        off += envEntries[i].length;
      }
      return ERRNO_SUCCESS;
    },
    args_sizes_get(countPtr, bufSizePtr) {
      const dv = view();
      dv.setUint32(countPtr, argEntries.length, true);
      dv.setUint32(bufSizePtr, argBufSize, true);
      return ERRNO_SUCCESS;
    },
    args_get(argvPtr, argvBufPtr) {
      const dv = view();
      const mem = bytes();
      let off = argvBufPtr;
      for (let i = 0; i < argEntries.length; i++) {
        dv.setUint32(argvPtr + i * 4, off, true);
        mem.set(argEntries[i], off);
        off += argEntries[i].length;
      }
      return ERRNO_SUCCESS;
    },

    clock_time_get(id, _precision, timePtr) {
      let ns;
      if (id === CLOCK_REALTIME) {
        ns = BigInt(Date.now()) * 1000000n;
      } else if (id === CLOCK_MONOTONIC) {
        ns = BigInt(Math.round(performance.now() * 1e6));
      } else {
        return ERRNO_NOSYS;
      }
      view().setBigUint64(timePtr, ns, true);
      return ERRNO_SUCCESS;
    },
    clock_res_get(_id, resPtr) {
      view().setBigUint64(resPtr, 1000000n, true);
      return ERRNO_SUCCESS;
    },
    random_get(bufPtr, bufLen) {
      const mem = bytes();
      for (let off = 0; off < bufLen; off += 65536) {
        crypto.getRandomValues(mem.subarray(bufPtr + off, bufPtr + Math.min(bufLen, off + 65536)));
      }
      return ERRNO_SUCCESS;
    },
    sched_yield() { return ERRNO_SUCCESS; },
    poll_oneoff(inPtr, outPtr, nsubs, neventsPtr) {
      const dv = view();
      let fired = 0;
      for (let i = 0; i < nsubs; i++) {
        const sub = inPtr + i * 48;
        const userdata = dv.getBigUint64(sub, true);
        const tag = dv.getUint8(sub + 8);
        if (tag === EVENTTYPE_CLOCK) {
          const timeoutNs = dv.getBigUint64(sub + 24, true);
          const flags = dv.getUint16(sub + 40, true);
          const ms = Number(timeoutNs / 1000000n);
          if ((flags & 1) === 0) sleepMs(ms);
        }
        const ev = outPtr + fired * 32;
        dv.setBigUint64(ev, userdata, true);
        dv.setUint16(ev + 8, ERRNO_SUCCESS, true);
        dv.setUint8(ev + 10, tag);
        fired++;
      }
      dv.setUint32(neventsPtr, fired, true);
      return ERRNO_SUCCESS;
    },
    proc_exit(code) {
      flushFd(1, true);
      flushFd(2, true);
      if (onExit) onExit(code);
      throw new ExitSignal(code);
    },
    proc_raise() { return ERRNO_NOSYS; },
  };

  return {
    imports: { wasi_snapshot_preview1: wasi, qi_host: makeQiHost(getMemory) },
    fs: memfs,
    /** 程序正常从 _start 返回时调用，把没带换行的尾巴吐出来 */
    flush() { flushFd(1, true); flushFd(2, true); },
    ExitSignal,
  };
}

function makeQiHost(getMemory) {
  let lastStatus = 0;
  let lastHeadersJson = '{}';
  const dec = new TextDecoder();
  const enc = new TextEncoder();
  const str = (ptr, len) => dec.decode(new Uint8Array(getMemory().buffer, ptr, len));
  const writeOut = (text, outPtr, outCap) => {
    const bytes = enc.encode(text);
    if (bytes.length > outCap) return bytes.length;
    new Uint8Array(getMemory().buffer, outPtr, bytes.length).set(bytes);
    return bytes.length;
  };
  const parseHeaders = (raw) => {
    const out = [];
    if (!raw) return out;
    const t = raw.trim();
    if (t.startsWith('{')) {
      try {
        for (const [k, v] of Object.entries(JSON.parse(t))) if (typeof v === 'string') out.push([k, v]);
        return out;
      } catch { /* 不是 JSON，按行解析 */ }
    }
    for (const line of raw.split('\n')) {
      const i = line.indexOf(':');
      if (i > 0) out.push([line.slice(0, i).trim(), line.slice(i + 1).trim()]);
    }
    return out;
  };
  const responseHeadersJson = (xhr) => {
    const obj = {};
    const all = typeof xhr.getAllResponseHeaders === 'function' ? xhr.getAllResponseHeaders() : '';
    for (const line of (all || '').split(/\r?\n/)) {
      const i = line.indexOf(':');
      if (i > 0) obj[line.slice(0, i).trim().toLowerCase()] = line.slice(i + 1).trim();
    }
    return JSON.stringify(obj);
  };

  return {
    qi_host_http_call(mPtr, mLen, uPtr, uLen, bPtr, bLen, hPtr, hLen, outPtr, outCap) {
      lastStatus = 0;
      lastHeadersJson = '{}';
      if (typeof XMLHttpRequest === 'undefined') return -2;
      const method = str(mPtr, mLen) || 'GET';
      const url = str(uPtr, uLen);
      const body = bLen > 0 ? str(bPtr, bLen) : null;
      const headers = hLen > 0 ? str(hPtr, hLen) : '';
      let text;
      try {
        const xhr = new XMLHttpRequest();
        xhr.open(method, url, false);
        for (const [k, v] of parseHeaders(headers)) xhr.setRequestHeader(k, v);
        xhr.send(body);
        lastStatus = xhr.status;
        lastHeadersJson = responseHeadersJson(xhr);
        text = xhr.responseText || '';
      } catch (e) {
        return (e && e.name === 'InvalidAccessError') ? -2 : -1;
      }
      return writeOut(text, outPtr, outCap);
    },
    qi_host_http_status() { return lastStatus; },
    qi_host_http_last_headers(outPtr, outCap) { return writeOut(lastHeadersJson, outPtr, outCap); },
  };
}

/**
 * 一步到位：取 wasm 字节、实例化、跑 _start，把输出交给回调。
 * 返回退出码（0 = 正常）。
 * @param {BufferSource} wasmBytes
 * @param {(text: string, fd: number) => void} onWrite
 * @param {{ env?: Record<string, string>, args?: string[], files?: Record<string, string | Uint8Array>, fs?: MemFS, stdin?: string }} [options]
 */
export async function runQiWasm(wasmBytes, onWrite, options = {}) {
  let instance;
  let exitCode = 0;
  const wasi = makeWasi(() => instance.exports.memory, onWrite, (code) => { exitCode = code; }, options);
  const result = await WebAssembly.instantiate(wasmBytes, wasi.imports);
  instance = result.instance;
  try {
    instance.exports._start();
    wasi.flush();
  } catch (err) {
    if (err instanceof wasi.ExitSignal) {
      // proc_exit 走异常出来是正常收尾
    } else {
      wasi.flush();
      throw err;
    }
  }
  return exitCode;
}

/**
 * 加载由 `qi --target wasm compile --lib` 生成的 WASI Reactor 库模块，
 * 自动调用 `_initialize()` 并提供字符串编解码与无泄漏调用助手。
 * @param {BufferSource} wasmBytes
 * @param {{ env?: Record<string, string>, files?: Record<string, string | Uint8Array>, fs?: MemFS, onWrite?: (text: string, fd: number) => void }} [options]
 */
export async function loadQiWasmLib(wasmBytes, options = {}) {
  let instance;
  const onWrite = options.onWrite || (() => {});
  const wasi = makeWasi(() => instance.exports.memory, onWrite, undefined, options);
  const result = await WebAssembly.instantiate(wasmBytes, wasi.imports);
  instance = result.instance;
  if (typeof instance.exports._initialize === 'function') {
    instance.exports._initialize();
  }

  const encoder = new TextEncoder();
  const decoder = new TextDecoder('utf-8');
  const { memory, qi_wasm_alloc, qi_wasm_free } = instance.exports;

  function allocString(text) {
    const encoded = encoder.encode(String(text));
    const ptr = qi_wasm_alloc(encoded.length + 1);
    const view = new Uint8Array(memory.buffer, ptr, encoded.length + 1);
    view.set(encoded);
    view[encoded.length] = 0;
    return ptr;
  }

  function readCString(ptr) {
    if (!ptr) return '';
    const mem = new Uint8Array(memory.buffer);
    let end = ptr;
    while (end < mem.length && mem[end] !== 0) end++;
    return decoder.decode(mem.subarray(ptr, end));
  }

  function free(ptr) {
    if (ptr) qi_wasm_free(ptr);
  }

  /**
   * 调用返回字符串（char*）的导出函数，自动为字符串参数分配/回收内存并释放返回值。
   */
  function callStringFn(name, ...args) {
    const fn = instance.exports[name];
    if (typeof fn !== 'function') throw new Error(`未找到导出函数: ${name}`);
    const allocated = [];
    const mapped = args.map((a) => {
      if (typeof a === 'string') {
        const p = allocString(a);
        allocated.push(p);
        return p;
      }
      return a;
    });
    let retPtr = 0;
    try {
      retPtr = fn(...mapped);
      wasi.flush();
      return readCString(retPtr);
    } finally {
      for (const p of allocated) free(p);
      if (retPtr) free(retPtr);
    }
  }

  return {
    exports: instance.exports,
    memory,
    fs: wasi.fs,
    allocString,
    readCString,
    free,
    callStringFn,
    flush: wasi.flush,
  };
}

/**
 * 在浏览器 Web Worker 里跑 Qi WASM（支持 标准库.HTTP / 标准库.大模型 同步请求，不卡主线程）。
 * @param {string | URL | ArrayBuffer} wasmUrlOrBytes  .wasm 的 URL 或 ArrayBuffer
 * @param {(text: string, fd: number) => void} onWrite
 * @param {{ env?: Record<string, string>, args?: string[], files?: Record<string, string>, workerUrl?: string | URL }} [options]
 * @returns {Promise<number>}
 */
export async function runQiWasmInWorker(wasmUrlOrBytes, onWrite, options = {}) {
  const wasmBytes = wasmUrlOrBytes instanceof ArrayBuffer
    ? wasmUrlOrBytes
    : await (await fetch(wasmUrlOrBytes)).arrayBuffer();
  const workerUrl = options.workerUrl || new URL('./qi-worker.js', import.meta.url);
  return new Promise((resolve, reject) => {
    const worker = new Worker(workerUrl, { type: 'module' });
    worker.onmessage = (ev) => {
      const msg = ev.data || {};
      if (msg.type === 'write') {
        onWrite(msg.text, msg.fd);
      } else if (msg.type === 'done') {
        worker.terminate();
        resolve(msg.code);
      } else if (msg.type === 'error') {
        worker.terminate();
        reject(new Error(msg.message));
      }
    };
    worker.onerror = (err) => {
      worker.terminate();
      reject(new Error(err.message || 'Worker 执行出错'));
    };
    worker.postMessage(
      { wasmBytes, env: options.env || {}, args: options.args || [], files: options.files || {} },
      [wasmBytes],
    );
  });
}
