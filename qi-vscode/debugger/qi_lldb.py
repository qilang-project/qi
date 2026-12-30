#!/usr/bin/env python3
"""LLDB support for Qi: readable values, Chinese stack traces, and inspection commands.

Loaded by `qi debug --lldb`, `qi dap` and the VS Code extension, or by hand:
    command script import ~/.local/share/qi/qi_lldb.py

Values: arrays list every element, dictionaries every entry, enums their active variant
with its payload; strings, booleans and functions print the way Qi writes them.
"""

import re
import struct

try:
    import lldb
except ImportError:
    lldb = None

# Object header, 24 bytes before every heap value: magic, refcount, capacity or size.
# The numbers must match QI_*_MAGIC in qi-runtime/src/stdlib/.
QI_STR_MAGIC = 0x5149535243310001
QI_OBJ_MAGIC = 0x51494F424A430001
QI_DICT_MAGIC = 0x5149444943540001
QI_CLO_MAGIC = 0x5149434C4F530001
HEADER_SIZE = 24
IMMORTAL_RC = 1 << 61
WEAK_BIT = 1 << 60

KINDS = {
    QI_STR_MAGIC: "字符串",
    QI_OBJ_MAGIC: "对象",
    QI_DICT_MAGIC: "字典",
    QI_CLO_MAGIC: "函数值",
}
CATEGORY = "qi"
MAX_TEXT = 4096
DICT_PAGE = 256
DICT_LIMIT = 4096
NO_KEY_LENGTH = (1 << 64) - 1


# ---- symbols ----------------------------------------------------------------


def demangle_qi_symbol(sym: str) -> str:
    """Decodes `_Z_<HEX>`, `__Z_<HEX>` and `___tramp__Z_<HEX>` to the Qi name."""
    if not sym:
        return sym
    s = sym.strip()
    is_tramp = False
    for prefix in ("___tramp_", "__tramp_"):
        if s.startswith(prefix):
            is_tramp = True
            s = s[len(prefix):]
            break
    match = re.fullmatch(r"_?_Z_([0-9A-Fa-f]+)(\..*)?", s)
    if not match:
        return sym
    try:
        decoded = bytes.fromhex(match.group(1)).decode("utf-8")
    except ValueError:
        return sym
    head, sep, tail = decoded.rpartition("#")
    if sep and tail.isdigit():
        decoded = head
    readable = decoded.replace("$", ".")
    return f"{readable} [函数值入口]" if is_tramp else readable


# ---- memory -----------------------------------------------------------------


def _read(process, addr: int, size: int):
    err = lldb.SBError()
    data = process.ReadMemory(addr, size, err)
    return data if err.Success() and data and len(data) == size else None


def _read_header(process, addr: int):
    """(magic, refcount, size), or None when `addr` is not a Qi heap value."""
    if addr < 4096 or addr % 8:
        return None
    raw = _read(process, addr - HEADER_SIZE, HEADER_SIZE)
    header = struct.unpack("<Qqq", raw) if raw else None
    return header if header and header[0] in KINDS else None


def _refcount(rc: int) -> str:
    return "常量" if rc >= IMMORTAL_RC else str(rc & (WEAK_BIT - 1))


def _quote(text: str) -> str:
    text = text.replace("\\", "\\\\").replace('"', '\\"')
    return '"' + text.replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t") + '"'


def _read_text(process, addr: int):
    """(text, byte length) of the string at `addr`, or None."""
    header = _read_header(process, addr)
    if header and header[0] == QI_STR_MAGIC:
        # The header holds the capacity; the content ends at the first NUL.
        size = max(0, min(header[2], MAX_TEXT)) + 1
        data = _read(process, addr, size)
        if data is None:
            return None
        data = data.split(b"\0", 1)[0]
    else:
        err = lldb.SBError()
        text = process.ReadCStringFromMemory(addr, MAX_TEXT, err)
        return (text, len(text.encode("utf-8", "replace"))) if err.Success() else None
    return data.decode("utf-8", "replace"), len(data)


# ---- values -----------------------------------------------------------------


def _object(value):
    """The heap object behind a Qi reference, as (raw struct value, address)."""
    raw = value.GetNonSyntheticValue()
    kind = raw.GetType().GetCanonicalType()
    if kind.IsReferenceType() or kind.IsPointerType():
        raw = raw.Dereference().GetNonSyntheticValue()
    addr = raw.GetLoadAddress()
    return raw, 0 if addr == lldb.LLDB_INVALID_ADDRESS else addr


def _field(struct_type, name: str):
    for i in range(struct_type.GetNumberOfFields()):
        field = struct_type.GetFieldAtIndex(i)
        if field.GetName() == name:
            return field
    return None


def _carried_type(value, name: str):
    """Element type of a zero-length member; see debug_info/composite.rs."""
    field = _field(value.GetType(), name)
    return field.GetType().GetArrayElementType() if field else None


def _describe(value) -> str:
    """One-line text for a value nested in another summary."""
    summary = value.GetSummary()
    if summary:
        return summary
    kind = value.GetType()
    if kind.IsReferenceType():
        return kind.GetDereferencedType().GetName() + " {…}"
    return value.GetValue() or "?"


class ArrayProvider:
    def __init__(self, value, _dict):
        self.value = value
        self.count = 0

    def update(self):
        self.count = 0
        self.raw, self.addr = _object(self.value)
        header = _read_header(self.raw.GetProcess(), self.addr)
        first = _field(self.raw.GetType(), "首元素")
        if header and header[0] == QI_OBJ_MAGIC and first:
            self.stride = 1 if first.GetType().GetByteSize() == 1 else 8
            length = self.raw.GetChildMemberWithName("长度").GetValueAsSigned(0)
            capacity = max(0, header[2] - 8) // self.stride
            self.count = max(0, min(length, capacity))
        return False

    def num_children(self):
        return self.count

    def has_children(self):
        return True

    def get_child_index(self, name):
        text = name.strip("[]")
        return int(text) if text.isdigit() else -1

    def get_child_at_index(self, i):
        if not 0 <= i < self.count:
            return None
        # Shift the whole struct so that its `首元素` lands on element i.
        at = self.raw.CreateValueFromAddress("数组", self.addr + i * self.stride, self.raw.GetType())
        return at.GetNonSyntheticValue().GetChildMemberWithName("首元素").Clone(f"[{i}]")


class DictProvider:
    def __init__(self, value, _dict):
        self.value = value
        self.entries = []
        self.total = 0

    def update(self):
        self.entries = []
        self.total = 0
        self.raw, self.addr = _object(self.value)
        self.entry_type = _carried_type(self.raw, "条目")
        process = self.raw.GetProcess()
        header = _read_header(process, self.addr)
        if not self.entry_type or not header or header[0] != QI_DICT_MAGIC:
            return False
        options = lldb.SBExpressionOptions()
        options.SetIgnoreBreakpoints(True)
        options.SetUnwindOnError(True)
        options.SetTryAllThreads(False)
        options.SetTimeoutInMicroSeconds(500_000)
        options.SetSuppressPersistentResult(True)
        while len(self.entries) < DICT_LIMIT:
            call = (
                "((unsigned long long (*)(unsigned long long, unsigned long long))"
                f"qi_dbg_dict_entries)({self.addr}ULL, {len(self.entries)}ULL)"
            )
            buf = self.raw.GetTarget().EvaluateExpression(call, options)
            addr = buf.GetValueAsUnsigned(0) if buf.GetError().Success() else 0
            head = _read(process, addr, 16) if addr else None
            if not head:
                break
            self.total, count = struct.unpack("<QQ", head)
            body = _read(process, addr + 16, count * 24) if count else None
            if not body:
                break
            for key, key_len, slot in struct.iter_unpack("<QQQ", body):
                self.entries.append((self._key(process, key, key_len, slot), slot))
            if count < DICT_PAGE:
                break
        return False

    def _key(self, process, key, key_len, slot):
        if key_len != NO_KEY_LENGTH:
            data = _read(process, key, min(key_len, MAX_TEXT)) if key_len else b""
            return _quote((data or b"").decode("utf-8", "replace"))
        kind = self.entry_type.GetFieldAtIndex(0).GetType().GetName()
        if kind == "浮点数":
            return repr(struct.unpack("<d", struct.pack("<Q", key))[0])
        if kind == "布尔":
            return "真" if key else "假"
        return str(struct.unpack("<q", struct.pack("<Q", key))[0])

    def num_children(self):
        return len(self.entries)

    def has_children(self):
        return True

    def get_child_index(self, name):
        for i, (key, _) in enumerate(self.entries):
            if name in (f"[{key}]", key):
                return i
        return -1

    def get_child_at_index(self, i):
        if not 0 <= i < len(self.entries):
            return None
        key, slot = self.entries[i]
        # `值` sits 8 bytes into 条目; line it up with the slot inside the table.
        entry = self.raw.CreateValueFromAddress("条目", slot - 8, self.entry_type)
        return entry.GetChildMemberWithName("值").Clone(f"[{key}]")


class EnumProvider:
    def __init__(self, value, _dict):
        self.value = value
        self.payload = None

    def update(self):
        self.payload = None
        self.raw, self.addr = _object(self.value)
        tag = self.raw.GetChildMemberWithName("标记").GetValue()
        cases = _carried_type(self.raw, "变体")
        if tag and cases and _field(cases, tag):
            value = self.raw.CreateValueFromAddress("变体", self.addr + 8, cases)
            self.payload = value.GetChildMemberWithName(tag)
        return False

    def num_children(self):
        return self.payload.GetNumChildren() if self.payload else 0

    def has_children(self):
        return self.payload is not None

    def get_child_index(self, name):
        return int(name) if name.isdigit() else -1

    def get_child_at_index(self, i):
        return self.payload.GetChildAtIndex(i) if self.payload else None


class LeafProvider:
    """Hides the first byte LLDB would list below a pointer."""

    def __init__(self, _value, _dict):
        pass

    def num_children(self):
        return 0

    def has_children(self):
        return False


def is_boxed_enum(kind, _dict):
    if kind.IsReferenceType():
        kind = kind.GetDereferencedType()
    count = kind.GetNumberOfFields()
    return (
        count >= 2
        and kind.GetFieldAtIndex(0).GetName() == "标记"
        and kind.GetFieldAtIndex(count - 1).GetName() == "变体"
    )


def _missing(value, magic):
    """Text for a variable that holds no object yet, or None."""
    raw, addr = _object(value)
    if addr == 0:
        return "空"
    header = _read_header(raw.GetProcess(), addr)
    return None if header and header[0] == magic else "未初始化"


def array_summary(value, _dict):
    provider = ArrayProvider(value, _dict)
    provider.update()
    return _missing(value, QI_OBJ_MAGIC) or f"长度 = {provider.count}"


def dict_summary(value, _dict):
    provider = DictProvider(value, _dict)
    provider.update()
    return _missing(value, QI_DICT_MAGIC) or f"长度 = {provider.total}"


def enum_summary(value, _dict):
    provider = EnumProvider(value, _dict)
    provider.update()
    tag = provider.raw.GetChildMemberWithName("标记").GetValue()
    # An unknown tag prints as a number or as `甲 | 0x10`.
    if not tag or tag[0].isdigit() or tag[0] == "-" or " " in tag:
        return "空" if provider.addr == 0 else "未初始化"
    items = [_describe(provider.get_child_at_index(i)) for i in range(provider.num_children())]
    return f"{tag}({', '.join(items)})" if items else tag


def string_summary(value, _dict):
    addr = value.GetNonSyntheticValue().GetValueAsUnsigned(0)
    if addr == 0:
        return "空"
    text = _read_text(value.GetProcess(), addr)
    return _quote(text[0]) if text else "未初始化"


def bool_summary(value, _dict):
    return "真" if value.GetNonSyntheticValue().GetValueAsUnsigned(0) & 1 else "假"


def function_summary(value, _dict):
    addr = value.GetNonSyntheticValue().GetValueAsUnsigned(0)
    if addr == 0:
        return "空"
    process = value.GetProcess()
    header = _read_header(process, addr)
    code = _read(process, addr, 8) if header and header[0] == QI_CLO_MAGIC else None
    if not code:
        return "未初始化"
    target = value.GetTarget()
    where = target.ResolveLoadAddress(struct.unpack("<Q", code)[0])
    context = target.ResolveSymbolContextForAddress(where, lldb.eSymbolContextEverything)
    name = context.GetFunction().GetName() or demangle_qi_symbol(context.GetSymbol().GetName())
    line = context.GetLineEntry()
    place = f" {line.GetFileSpec().GetFilename()}:{line.GetLine()}" if line.IsValid() else ""
    return f"{name or hex(addr)}{place}"


# ---- commands ---------------------------------------------------------------


def _frame(debugger):
    return debugger.GetSelectedTarget().GetProcess().GetSelectedThread().GetSelectedFrame()


def _lookup(debugger, path: str):
    """Resolves `变量`, `变量.字段`, `变量[0]`, `变量["键"]`, or any expression LLDB accepts."""
    frame = _frame(debugger)
    parts = re.findall(r'\[[^\]]*\]|[^.\[\]的]+', path)
    value = frame.FindVariable(parts[0]) if parts else None
    if value and value.IsValid():
        for part in parts[1:]:
            value = value.GetChildMemberWithName(part)
            if not value.IsValid():
                return None
        return value
    value = frame.EvaluateExpression(path)
    return value if value.IsValid() and value.GetError().Success() else None


def _address(value) -> int:
    kind = value.GetType().GetCanonicalType()
    if kind.IsReferenceType() or kind.GetTypeClass() == lldb.eTypeClassStruct:
        return _object(value)[1]
    return value.GetNonSyntheticValue().GetValueAsUnsigned(0)


def _command(usage: str):
    """Wraps `run(debugger, argument) -> text` as an LLDB command taking one value."""

    def wrap(run):
        def command(debugger, argument, result, _dict):
            argument = argument.strip()
            if not argument:
                result.SetError(f"用法: {usage}")
                return
            value = _lookup(debugger, argument)
            if value is None:
                result.SetError(f"找不到: {argument}")
                return
            result.AppendMessage(run(value))

        command.__doc__ = usage
        return command

    return wrap


def cmd_qi_demangle(_debugger, command, result, _dict):
    """qi-demangle <符号>"""
    if command.strip():
        result.AppendMessage(demangle_qi_symbol(command))
    else:
        result.SetError("用法: qi-demangle <符号>")


def cmd_qi_bt(debugger, command, result, _dict):
    """qi-bt [帧数]"""
    thread = debugger.GetSelectedTarget().GetProcess().GetSelectedThread()
    if not thread.IsValid():
        result.SetError("没有线程")
        return
    limit = int(command) if command.strip().isdigit() else 40
    for i in range(min(thread.GetNumFrames(), limit)):
        frame = thread.GetFrameAtIndex(i)
        line = frame.GetLineEntry()
        place = f" {line.GetFileSpec().GetFilename()}:{line.GetLine()}" if line.IsValid() else ""
        name = demangle_qi_symbol(frame.GetFunctionName() or "?")
        result.AppendMessage(f"  #{i:<2d} {name}{place}")


def cmd_qi_var(debugger, command, result, _dict):
    """qi-var [变量]"""
    path = command.strip()
    if path:
        value = _lookup(debugger, path)
        if value is None:
            result.SetError(f"找不到: {path}")
            return
        values = [value]
    else:
        values = _frame(debugger).GetVariables(True, True, False, True)
    for value in values:
        result.AppendMessage(str(value))


@_command("qi-str <变量>")
def cmd_qi_str(value):
    addr = _address(value)
    header = _read_header(value.GetProcess(), addr)
    text = _read_text(value.GetProcess(), addr) if addr else None
    if text is None:
        return "空"
    rc = f"rc = {_refcount(header[1])}, " if header else ""
    return f"({rc}字节 = {text[1]}) {_quote(text[0])}"


@_command("qi-arr <变量>")
def cmd_qi_arr(value):
    header = _read_header(value.GetProcess(), _address(value))
    return (f"rc = {_refcount(header[1])}\n" if header else "") + str(value)


@_command("qi-obj <变量>")
def cmd_qi_obj(value):
    addr = _address(value)
    header = _read_header(value.GetProcess(), addr)
    if not header:
        return f"0x{addr:x} 不是堆对象"
    magic, rc, size = header
    # Dictionaries keep flags, not a size, in the third word.
    tail = "" if magic == QI_DICT_MAGIC else f", 字节 = {size}"
    return f"0x{addr:x} {KINDS[magic]} (rc = {_refcount(rc)}{tail})"


def __lldb_init_module(debugger, _dict):
    module = __name__
    run = debugger.HandleCommand
    for name in ("bt", "var", "str", "arr", "obj", "demangle"):
        run(f"command script add -o -f {module}.cmd_qi_{name} qi-{name}")

    def add(matcher, summary, provider="LeafProvider"):
        # -e lists children below the summary line; -v leaves out the address.
        run(f"type summary add -w {CATEGORY} -e -v -F {module}.{summary} {matcher}")
        run(f"type synthetic add -w {CATEGORY} -l {module}.{provider} {matcher}")

    add("-x '^数组<.+>$'", "array_summary", "ArrayProvider")
    add("-x '^字典<.+>$'", "dict_summary", "DictProvider")
    add(f"--recognizer-function {module}.is_boxed_enum", "enum_summary", "EnumProvider")
    add("字符串", "string_summary")
    add("布尔", "bool_summary")
    add("函数", "function_summary")
    run(f"type category enable {CATEGORY}")
