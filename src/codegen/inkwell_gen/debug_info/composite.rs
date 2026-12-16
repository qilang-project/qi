//! 复合类型的 DWARF 条目 —— 让 `frame variable` 能展开字段，而不是只给一个地址。
//!
//! 上一轮把结构体/数组/枚举一律近似成 `void*`：lldb 打得出 `0x600000c0d340`，
//! 但看不见 `年龄 = 18`。调试的价值有一多半在这儿 —— 看得到地址而看不到内容，
//! 等于还是得靠 `打印` 猜。
//!
//! ## 为什么用 DW_TAG_reference_type 而不是 pointer
//!
//! qi 的结构体/数组/装箱枚举**在语义上就是引用**：堆分配、按指针传参、赋值即别名、
//! 没有值语义的拷贝。DWARF 的 reference 恰好是这个意思，标它是照实说，不是取巧。
//! 附带好处很实际：lldb 对 reference 会自动透视到被引对象，`frame variable 某学生`
//! 直接列字段；标成 pointer 的话得记得敲 `frame variable --ptr-depth 1`，
//! 而 `frame variable`（无参数，最常用的那条）只会打一行地址。
//!
//! ## 递归怎么终止（这是最容易死循环的地方）
//!
//! `结构体 节点 { 值: 整数, 下一个: 节点 }` —— 建 节点 的 DIType 需要 节点 的 DIType。
//! LLVM 的正解是 createReplaceableCompositeType 占位 + RAUW，但 inkwell 0.8 没导出
//! 它（也没导出 forward decl），走 llvm-sys 裸指针得新加一个必须与 inkwell 版本
//! 对齐的依赖。
//!
//! 这里改用**限深展开**：类型按 (类型键, 剩余深度) 缓存，字段递归时深度 -1，
//! 归零就退回不透明 `void*`。深度严格递减 ⇒ 一定终止，且因为缓存键含深度，
//! 生成的 DICompositeType 总数上限是 `类型数 × (最大展开深度+1)` —— 不会指数爆炸。
//! 代价是链表在 lldb 里能连续点开 [`最大展开深度`] 层，再深显示成地址；
//! 对「看一眼这个节点长什么样」这个真实需求，够用。
//!
//! ## 数组只展开长度 + 首元素
//!
//! qi 数组的内存形状是 `[长度@槽0, 元素0@槽1, 元素1@槽2, …]`，元素个数是**运行期**
//! 才知道的。DWARF 表达「长度由同结构里另一个成员决定」要 DW_AT_count 指向那个
//! 成员的 DIE，inkwell 的 `create_array_type` 只接受编译期常量区间，做不到。
//! 所以这里建成 `{ 长度, 首元素 }` 两个成员：长度是真的，首元素让人一眼看到
//! 元素类型和第一个值。**整个数组的逐元素展开做不了**，别期待。

use super::super::types::{ElemType, QiType};
use super::super::CodegenBackend;
use super::DW_ATE_SIGNED_CHAR;
use inkwell::debug_info::{AsDIScope, DIFlagsConstants, DIType};

/// DW_TAG_reference_type。inkwell 只透传 u32，没给常量。
const DW_TAG_REFERENCE_TYPE: u32 = 0x10;

/// 复合类型往下展开几层 —— 自引用结构体靠它终止。见模块头。
/// 3 层的意思：`链表.头.下一个.下一个` 看得到字段，再下一层是地址。
pub(super) const MAX_EXPAND_DEPTH: u8 = 3;

/// 缓存键的类型前缀。字符串拼接而非 enum，纯粹因为键还要带深度，
/// 组一个 (String, u8) 比多定义一个派生 Hash 的 enum 短。
fn struct_key(idx: u32) -> String {
    format!("s{}", idx)
}
fn array_key(e: ElemType) -> String {
    format!("a{:?}", e)
}
fn enum_key(idx: u32, boxed: bool) -> String {
    format!("{}{}", if boxed { "be" } else { "e" }, idx)
}

impl<'ctx> CodegenBackend<'ctx> {
    /// Qi 类型 → DIType，带展开深度预算。深度是**结构层数**，不是指针跳数。
    pub(super) fn dbg_type_depth(&mut self, t: QiType, depth_val: u8) -> Option<DIType<'ctx>> {
        match t {
            QiType::Struct(idx) => self.dbg_struct_type(idx, depth_val),
            QiType::Array(e) => self.dbg_array_type(e, depth_val),
            QiType::Enum(idx) => self.dbg_enum_tag_type(idx),
            QiType::BoxedEnum(idx) => self.dbg_boxed_enum_type(idx, depth_val),
            // 其余（基础类型 / 字符串 / 函数值 / 通道 / 未来 / 裸指针）走原有近似。
            _ => self.dbg_scalar_type(t),
        }
    }

    /// 结构体 → `引用 → DW_TAG_structure_type{ 逐字段 DW_TAG_member }`。
    /// 字段名是中文原名，偏移/大小从 TargetData 取（`{ptr, i1, i64}` 的第三个字段
    /// 在 16 不在 9 —— 手算这个迟早算错，问 LLVM 最省事）。
    fn dbg_struct_type(&mut self, idx: u32, depth_val: u8) -> Option<DIType<'ctx>> {
        if depth_val == 0 {
            return self.dbg_opaque_ptr();
        }
        let key = (struct_key(idx), depth_val);
        if let Some(t) = self.debug.as_ref()?.compound_ty.get(&key) {
            return Some(*t);
        }
        // 结构体信息要先复制出来：下面递归建字段 DIType 会 &mut self。
        let (name, field_name, field_types) = {
            let info = self.symbol.struct_info(idx)?;
            (
                info.name.clone(),
                info.field_name.clone(),
                info.field_types.clone(),
            )
        };
        let st = self.get_struct_llvm(idx).ok()?;
        // 字段名/字段类型 长度不一致是登记期的内部错误，这里宁可不发条目也不越界。
        if field_name.len() != field_types.len() {
            return self.dbg_opaque_ptr();
        }

        // 先把字段的 DIType 全部建好（递归，期间不能持有 self.调试 的借用）。
        let mut field_di: Vec<DIType<'ctx>> = Vec::with_capacity(field_types.len());
        for t in &field_types {
            let dt = self
                .dbg_type_depth(*t, depth_val - 1)
                .or_else(|| self.dbg_opaque_ptr())?;
            field_di.push(dt);
        }

        let (total_bit_width, align_bits) = self.dbg_layout(&st);
        let offset: Vec<u64> = (0..field_name.len())
            .map(|i| self.dbg_field_offset(st, i as u32))
            .collect();

        let d = self.debug.as_mut()?;
        let file = d.unit.get_file();
        let scope = d.unit.as_debug_info_scope();
        let members: Vec<DIType<'ctx>> = field_name
            .iter()
            .enumerate()
            .map(|(i, nm)| {
                d.gen
                    .create_member_type(
                        scope,
                        nm,
                        file,
                        0,
                        field_di[i].get_size_in_bits(),
                        field_di[i].get_align_in_bits(),
                        offset[i] * 8,
                        DIFlagsConstants::PUBLIC,
                        field_di[i],
                    )
                    .as_type()
            })
            .collect();
        let compound = d.gen.create_struct_type(
            scope,
            &name,
            file,
            0,
            total_bit_width,
            align_bits,
            DIFlagsConstants::PUBLIC,
            None,
            &members,
            0,
            None,
            // unique_id 带深度：同一结构体的不同深度副本是**不同**的类型条目，
            // 共用 id 会被 LLVM 的类型去重合并掉，深层那份就没了。
            &format!("qi.s{}.d{}", idx, depth_val),
        );
        let ref_val = d
            .gen
            .create_reference_type(compound.as_type(), DW_TAG_REFERENCE_TYPE)
            .as_type();
        d.compound_ty.insert(key, ref_val);
        Some(ref_val)
    }

    /// 数组 → `引用 → { 长度: 整数, 首元素: T }`。只有这两个成员，见模块头。
    fn dbg_array_type(&mut self, e: ElemType, depth_val: u8) -> Option<DIType<'ctx>> {
        if depth_val == 0 {
            return self.dbg_opaque_ptr();
        }
        let key = (array_key(e), depth_val);
        if let Some(t) = self.debug.as_ref()?.compound_ty.get(&key) {
            return Some(*t);
        }
        let elem_di = self
            .dbg_type_depth(e.scalar(), depth_val - 1)
            .or_else(|| self.dbg_opaque_ptr())?;
        let len_di = self.dbg_scalar_type(QiType::Int)?;
        // 首元素的字节偏移 = 一个「槽」的宽度。数组访问走
        // `GEP(元素llvm类型, base, 下标+1)`，所以槽宽就是元素 LLVM 类型的 ABI 大小
        // —— 这里照抄那份真相，不假设它是 8（布尔元素目前确实不是，见报告）。
        let slot_width = {
            let et = self.elem_llvm_type(e);
            self.dbg_layout(&et).0 / 8
        };
        let elem_name = elem_type_name(e);

        let d = self.debug.as_mut()?;
        let file = d.unit.get_file();
        let scope = d.unit.as_debug_info_scope();
        let len_member = d
            .gen
            .create_member_type(
                scope,
                "长度",
                file,
                0,
                64,
                64,
                0,
                DIFlagsConstants::PUBLIC,
                len_di,
            )
            .as_type();
        let first_member = d
            .gen
            .create_member_type(
                scope,
                "首元素",
                file,
                0,
                elem_di.get_size_in_bits(),
                elem_di.get_align_in_bits(),
                slot_width * 8,
                DIFlagsConstants::PUBLIC,
                elem_di,
            )
            .as_type();
        let compound = d.gen.create_struct_type(
            scope,
            &format!("数组<{}>", elem_name),
            file,
            0,
            (slot_width + 8) * 8,
            64,
            DIFlagsConstants::PUBLIC,
            None,
            &[len_member, first_member],
            0,
            None,
            &format!("qi.arr.{:?}.d{}", e, depth_val),
        );
        let ref_val = d
            .gen
            .create_reference_type(compound.as_type(), DW_TAG_REFERENCE_TYPE)
            .as_type();
        d.compound_ty.insert(key, ref_val);
        Some(ref_val)
    }

    /// 无载荷枚举 → DW_TAG_enumeration_type（i64 底层）。
    /// 这层是纯赚：变量本来打出来是 `2`，现在打出来是 `绿`。
    fn dbg_enum_tag_type(&mut self, idx: u32) -> Option<DIType<'ctx>> {
        self.dbg_enum_tag(idx)
    }

    /// 建（或取缓存）某枚举的 tag 枚举类型。装箱枚举的 `标记` 成员也用它。
    fn dbg_enum_tag(&mut self, idx: u32) -> Option<DIType<'ctx>> {
        let key = (enum_key(idx, false), 0u8);
        if let Some(t) = self.debug.as_ref()?.compound_ty.get(&key) {
            return Some(*t);
        }
        let (name, variant): (String, Vec<(String, i64)>) = {
            let info = self.symbol.enum_def.get(idx as usize)?;
            (
                super::super::enum_gen::enum_display_name(&info.name),
                info.variant
                    .iter()
                    .map(|v| (v.name.clone(), v.tag))
                    .collect(),
            )
        };
        let underlying = self.dbg_scalar_type(QiType::Int)?;
        let d = self.debug.as_mut()?;
        let file = d.unit.get_file();
        let scope = d.unit.as_debug_info_scope();
        let enum_items: Vec<_> = variant
            .iter()
            .map(|(nm, tag)| d.gen.create_enumerator(nm, *tag, false))
            .collect();
        let t = d
            .gen
            .create_enumeration_type(scope, &name, file, 0, 64, 64, &enum_items, underlying)
            .as_type();
        d.compound_ty.insert(key, t);
        Some(t)
    }

    /// 装箱枚举 → `引用 → { 标记: <枚举>, 载荷0..n: 整数 }`。
    ///
    /// 载荷槽按**变体**才知道真类型（`有(字符串)` 和 `有(整数)` 共用槽 1），
    /// DWARF 表达这个要 variant part（DW_TAG_variant_part，DWARF 5 且 LLVM 侧
    /// 只有 Rust 在用，lldb 对 C 语言 CU 不认）。所以载荷一律标成 整数，
    /// 显示的是**位模式**：整数载荷直接可读，浮点/字符串载荷得自己解释。
    /// 至少 `标记` 是准的 —— 知道当前是哪个变体，比什么都没有强得多。
    fn dbg_boxed_enum_type(&mut self, idx: u32, depth_val: u8) -> Option<DIType<'ctx>> {
        if depth_val == 0 {
            return self.dbg_opaque_ptr();
        }
        let key = (enum_key(idx, true), depth_val);
        if let Some(t) = self.debug.as_ref()?.compound_ty.get(&key) {
            return Some(*t);
        }
        let (name, payload_slot_count) = {
            let info = self.symbol.enum_def.get(idx as usize)?;
            (
                super::super::enum_gen::enum_display_name(&info.name),
                info.max_payload_slots,
            )
        };
        let tagdi = self.dbg_enum_tag(idx)?;
        let int_di = self.dbg_scalar_type(QiType::Int)?;

        let d = self.debug.as_mut()?;
        let file = d.unit.get_file();
        let scope = d.unit.as_debug_info_scope();
        let mut members: Vec<DIType<'ctx>> = vec![d
            .gen
            .create_member_type(
                scope,
                "标记",
                file,
                0,
                64,
                64,
                0,
                DIFlagsConstants::PUBLIC,
                tagdi,
            )
            .as_type()];
        for i in 0..payload_slot_count {
            members.push(
                d.gen
                    .create_member_type(
                        scope,
                        &format!("载荷{}", i),
                        file,
                        0,
                        64,
                        64,
                        ((i as u64) + 1) * 64,
                        DIFlagsConstants::PUBLIC,
                        int_di,
                    )
                    .as_type(),
            );
        }
        let compound = d.gen.create_struct_type(
            scope,
            &name,
            file,
            0,
            ((payload_slot_count as u64) + 1) * 64,
            64,
            DIFlagsConstants::PUBLIC,
            None,
            &members,
            0,
            None,
            &format!("qi.be{}.d{}", idx, depth_val),
        );
        let ref_val = d
            .gen
            .create_reference_type(compound.as_type(), DW_TAG_REFERENCE_TYPE)
            .as_type();
        d.compound_ty.insert(key, ref_val);
        Some(ref_val)
    }

    /// LLVM 类型的 (位宽, 对齐位)。没有 TargetData 时（单测路径）退回 64/64
    /// —— qi 的槽本来就都是 8 字节，退化值不会把常见形状算错。
    fn dbg_layout(&self, t: &dyn inkwell::types::AnyType<'ctx>) -> (u64, u32) {
        match self.target_data.as_ref() {
            Some(td) => (td.get_bit_size(t), td.get_abi_alignment(t) * 8),
            None => (64, 64),
        }
    }

    /// 结构体第 i 个字段的**字节**偏移。没有 TargetData 时退回 i*8。
    fn dbg_field_offset(&self, st: inkwell::types::StructType<'ctx>, i: u32) -> u64 {
        match self.target_data.as_ref() {
            Some(td) => td.offset_of_element(&st, i).unwrap_or((i as u64) * 8),
            None => (i as u64) * 8,
        }
    }

    /// 不透明 `void*`（深度耗尽 / 拿不到布局时的兜底）。与旧行为一致。
    pub(super) fn dbg_opaque_ptr(&mut self) -> Option<DIType<'ctx>> {
        let d = self.debug.as_mut()?;
        if d.opaque_ptr.is_none() {
            let u = d
                .gen
                .create_basic_type("字节", 8, DW_ATE_SIGNED_CHAR, DIFlagsConstants::PUBLIC)
                .ok()?;
            let p = d.gen.create_pointer_type(
                "指针",
                u.as_type(),
                64,
                64,
                inkwell::AddressSpace::default(),
            );
            d.opaque_ptr = Some(p.as_type());
        }
        d.opaque_ptr
    }
}

/// 元素类型的显示名（进 `数组<…>` 的类型名）。
fn elem_type_name(e: ElemType) -> &'static str {
    match e {
        ElemType::Int => "整数",
        ElemType::Float => "浮点数",
        ElemType::Bool => "布尔",
        ElemType::Pointer => "字符串",
        ElemType::Struct(_) => "结构体",
        ElemType::Nested(_) => "数组",
        ElemType::Dict(_) => "字典",
        ElemType::FnValue(_) => "函数",
    }
}
