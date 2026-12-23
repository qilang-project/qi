#!/usr/bin/env python3
"""Qi 语言 LLDB 调试增强脚本（中文符号反修饰 + RC 对象/字符串/数组检视）。

使用方式：
  - `qi debug --lldb 程序.qi` 自动加载
  - VSCode F5 调试（CodeLLDB）自动加载
  - 手动在 LLDB 中执行：`command script import ~/.local/share/qi/qi_lldb.py`

新增 LLDB 命令：
  - `qi-bt`               打印当前线程调用栈（自动把 `_Z_<HEX>` 还原为中文 `包名.函数名`）
  - `qi-demangle <符号>`  反修饰单个 Qi LLVM 符号
  - `qi-str <表达式>`     检视 Qi RC 字符串（展示 UTF-8 内容、引用计数 rc、字节长度 len）
  - `qi-arr <表达式>`     检视 Qi 数组（展示长度与前 16 个槽位值）
  - `qi-obj <表达式>`     检视 Qi RC 对象头（magic / refcount / size）
"""

import re
import struct

try:
    import lldb
except ImportError:
    lldb = None

QI_STR_MAGIC = 0x5149535452420001
QI_OBJ_MAGIC = 0x51494F424A430001
QI_CLO_MAGIC = 0x5149434C4F530001
QI_DICT_MAGIC = 0x5149444943540001
HEADER_SIZE = 24


def demangle_qi_symbol(sym: str) -> str:
    """将 `_Z_<HEX>` / `__Z_<HEX>` / `___tramp__Z_<HEX>` 解码为中文可读函数名。"""
    if not sym:
        return sym
    s = sym.strip()
    is_tramp = False
    for prefix in ("___tramp_", "__tramp_"):
        if s.startswith(prefix):
            is_tramp = True
            s = s[len(prefix):]
            break
    hex_part = None
    for prefix in ("__Z_", "_Z_"):
        if s.startswith(prefix):
            hex_part = s[len(prefix):]
            break
    if not hex_part or len(hex_part) % 2 != 0:
        return sym
    try:
        decoded = bytes.fromhex(hex_part).decode("utf-8")
    except Exception:
        return sym
    if "#" in decoded:
        head, tail = decoded.rsplit("#", 1)
        if tail.isdigit():
            decoded = head
    readable = decoded.replace("$", ".")
    return f"{readable} [函数值入口]" if is_tramp else readable


def demangle_text(text: str) -> str:
    pat = re.compile(r"(?:___tramp_|__tramp_)?__?Z_[0-9A-Fa-f]+")
    return pat.sub(lambda m: demangle_qi_symbol(m.group(0)), text)


def _read_ptr_addr(debugger, expr: str):
    target = debugger.GetSelectedTarget()
    process = target.GetProcess()
    frame = process.GetSelectedThread().GetSelectedFrame()
    val = frame.EvaluateExpression(expr)
    if not val.IsValid() or val.GetError().Fail():
        return None, None, f"表达式求值失败: {val.GetError()}"
    addr = val.GetValueAsUnsigned(0)
    if addr == 0:
        return process, 0, "空指针 (null)"
    return process, addr, None


def _read_header(process, addr: int):
    err = lldb.SBError()
    raw = process.ReadMemory(addr - HEADER_SIZE, HEADER_SIZE, err)
    if err.Fail() or not raw or len(raw) != HEADER_SIZE:
        return None
    return struct.unpack("<Qqq", raw)


def cmd_qi_demangle(debugger, command, result, _internal_dict):
    sym = command.strip()
    if not sym:
        result.AppendMessage("用法: qi-demangle <_Z_HEX符号>")
        return
    result.AppendMessage(demangle_qi_symbol(sym))


def cmd_qi_bt(debugger, command, result, _internal_dict):
    target = debugger.GetSelectedTarget()
    process = target.GetProcess()
    thread = process.GetSelectedThread()
    if not thread.IsValid():
        result.AppendMessage("当前没有活跃线程")
        return
    limit = 40
    if command.strip().isdigit():
        limit = int(command.strip())
    result.AppendMessage(f"=== Qi 中文调用栈 (线程 #{thread.GetIndexID()}) ===")
    for i in range(min(thread.GetNumFrames(), limit)):
        f = thread.GetFrameAtIndex(i)
        raw_name = f.GetFunctionName() or "<未知>"
        cn_name = demangle_qi_symbol(raw_name)
        le = f.GetLineEntry()
        loc = ""
        if le.IsValid() and le.GetFileSpec().IsValid():
            loc = f" at {le.GetFileSpec().GetFilename()}:{le.GetLine()}"
        result.AppendMessage(f"  #{i:<2d} 0x{f.GetPC():016x} {cn_name}{loc}")


def cmd_qi_str(debugger, command, result, _internal_dict):
    expr = command.strip()
    if not expr:
        result.AppendMessage("用法: qi-str <变量或地址表达式>")
        return
    process, addr, err = _read_ptr_addr(debugger, expr)
    if err:
        result.AppendMessage(err)
        return
    hdr = _read_header(process, addr)
    mem_err = lldb.SBError()
    if hdr and hdr[0] == QI_STR_MAGIC:
        _, rc, slen = hdr
        data = process.ReadMemory(addr, max(0, min(slen, 4096)), mem_err)
        text = data.decode("utf-8", errors="replace") if (not mem_err.Fail() and data) else ""
        rc_label = "不朽常量" if rc >= (1 << 60) else str(rc)
        result.AppendMessage(f'Qi字符串(rc={rc_label}, len={slen}): "{text}"')
    else:
        cstr = process.ReadCStringFromMemory(addr, 512, mem_err)
        result.AppendMessage(f'C字符串(非RC头): "{cstr}"')


def cmd_qi_obj(debugger, command, result, _internal_dict):
    expr = command.strip()
    if not expr:
        result.AppendMessage("用法: qi-obj <变量或地址表达式>")
        return
    process, addr, err = _read_ptr_addr(debugger, expr)
    if err:
        result.AppendMessage(err)
        return
    hdr = _read_header(process, addr)
    if not hdr:
        result.AppendMessage(f"无法读取 0x{addr:x} 前 24 字节头")
        return
    magic, rc, size = hdr
    kind = {
        QI_OBJ_MAGIC: "RC对象/结构体/数组",
        QI_STR_MAGIC: "RC字符串",
        QI_CLO_MAGIC: "RC闭包",
        QI_DICT_MAGIC: "RC字典",
    }.get(magic, f"未知magic(0x{magic:016x})")
    rc_label = "不朽" if rc >= (1 << 60) else str(rc)
    result.AppendMessage(f"0x{addr:x} -> {kind} (rc={rc_label}, size={size} bytes)")


def cmd_qi_arr(debugger, command, result, _internal_dict):
    expr = command.strip()
    if not expr:
        result.AppendMessage("用法: qi-arr <数组变量或地址>")
        return
    process, addr, err = _read_ptr_addr(debugger, expr)
    if err:
        result.AppendMessage(err)
        return
    hdr = _read_header(process, addr)
    mem_err = lldb.SBError()
    len_raw = process.ReadMemory(addr, 8, mem_err)
    if mem_err.Fail() or not len_raw or len(len_raw) != 8:
        result.AppendMessage("无法读取数组长度头")
        return
    length = struct.unpack("<q", len_raw)[0]
    rc_info = f", rc={hdr[1]}, cap_bytes={hdr[2]}" if (hdr and hdr[0] == QI_OBJ_MAGIC) else ""
    result.AppendMessage(f"Qi数组(长度={length}{rc_info}):")
    show = max(0, min(length, 16))
    for i in range(show):
        slot_raw = process.ReadMemory(addr + (i + 1) * 8, 8, mem_err)
        if mem_err.Fail() or not slot_raw:
            break
        val = struct.unpack("<q", slot_raw)[0]
        result.AppendMessage(f"  [{i}] = {val} (0x{val & 0xFFFFFFFFFFFFFFFF:x})")
    if length > show:
        result.AppendMessage(f"  ... 共 {length} 项")


def __lldb_init_module(debugger, _internal_dict):
    debugger.HandleCommand("command script add -f qi_lldb.cmd_qi_bt qi-bt")
    debugger.HandleCommand("command script add -f qi_lldb.cmd_qi_demangle qi-demangle")
    debugger.HandleCommand("command script add -f qi_lldb.cmd_qi_str qi-str")
    debugger.HandleCommand("command script add -f qi_lldb.cmd_qi_arr qi-arr")
    debugger.HandleCommand("command script add -f qi_lldb.cmd_qi_obj qi-obj")
    print("[qi-lldb] 已加载 Qi 中文调试增强命令: qi-bt / qi-demangle / qi-str / qi-arr / qi-obj")
