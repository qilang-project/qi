//! DWARF entries for composite types, so `frame variable` shows contents instead of an address.
//!
//! Structs, arrays, dictionaries and boxed enums are heap objects passed by pointer, so they
//! are described as DW_TAG_reference_type: LLDB looks through references without being asked.
//!
//! Self-referential types use a placeholder that is replaced once the real type exists, so
//! every type is described once and can be followed to any depth.
//!
//! DWARF cannot say "the length is stored next to the data" or "the payload type depends on
//! the tag" in a form LLDB accepts from C. Those facts are carried by zero-length members
//! (`变体`, `条目`): they occupy no memory, and `qi_lldb.py` reads their element types to
//! expand every array element, dictionary entry and enum payload.

use super::super::types::{ElemType, QiType};
use super::super::CodegenBackend;
use super::DW_ATE_SIGNED_CHAR;
use inkwell::debug_info::{AsDIScope, DIFile, DIFlagsConstants, DIScope, DIType};

/// DW_TAG_reference_type; inkwell only passes the raw number through.
const DW_TAG_REFERENCE_TYPE: u32 = 0x10;

/// One member of a composite: name, type, size in bits, offset in bits.
struct Member<'ctx> {
    name: String,
    ty: DIType<'ctx>,
    size: u64,
    offset: u64,
}

impl<'ctx> CodegenBackend<'ctx> {
    /// Describes `t`, or `None` for types that have no value (`空`).
    pub(super) fn dbg_type(&mut self, t: QiType) -> Option<DIType<'ctx>> {
        match t {
            QiType::Struct(idx) => self.dbg_struct_type(idx),
            QiType::Array(e) => self.dbg_array_type(e),
            QiType::Dict(_) => self.dbg_dict_type(t),
            QiType::Enum(idx) => self.dbg_enum_tag(idx),
            QiType::BoxedEnum(idx) => self.dbg_boxed_enum_type(idx),
            _ => self.dbg_scalar_type(t),
        }
    }

    /// Like [`Self::dbg_type`], with an opaque pointer where a type cannot be described.
    fn dbg_type_or_opaque(&mut self, t: QiType) -> Option<DIType<'ctx>> {
        self.dbg_type(t).or_else(|| self.dbg_opaque_ptr())
    }

    /// The type name as written in Qi source.
    pub(super) fn dbg_type_name(&self, t: QiType) -> String {
        let elem = |e: ElemType| self.dbg_type_name(e.scalar());
        match t {
            QiType::Int | QiType::Unknown => "整数".into(),
            QiType::Float => "浮点数".into(),
            QiType::Bool => "布尔".into(),
            QiType::String => "字符串".into(),
            QiType::Void => "空".into(),
            QiType::Pointer => "指针".into(),
            QiType::FnValue(_) => "函数".into(),
            QiType::Array(e) => format!("数组<{}>", elem(e)),
            QiType::Channel(e) => format!("通道<{}>", elem(e)),
            QiType::Future(e) => format!("未来<{}>", elem(e)),
            QiType::Dict(_) => match t.dict_key_val() {
                Some((k, v)) => format!("字典<{}, {}>", elem(k), elem(v)),
                None => "字典".into(),
            },
            QiType::Struct(idx) => {
                let all = self.symbol.struct_def.iter().map(|s| (&s.name, &s.pkg));
                Self::dbg_unique_name(all, idx, "结构体")
            }
            QiType::Enum(idx) | QiType::BoxedEnum(idx) => {
                let all = self.symbol.enum_def.iter().map(|e| (&e.name, &e.pkg));
                super::super::enum_gen::enum_display_name(&Self::dbg_unique_name(all, idx, "枚举"))
            }
        }
    }

    /// Name of entry `idx`, as `包.名` only if another package declares the same name: LLDB
    /// treats C types with equal names as one type and would show the wrong fields.
    fn dbg_unique_name<'a>(
        mut all: impl Iterator<Item = (&'a String, &'a Option<String>)> + Clone,
        idx: u32,
        fallback: &str,
    ) -> String {
        let Some((name, pkg)) = all.clone().nth(idx as usize) else {
            return fallback.into();
        };
        match pkg {
            Some(pkg) if all.any(|(n, p)| n == name && p.as_ref() != Some(pkg)) => {
                format!("{pkg}.{name}")
            }
            _ => name.clone(),
        }
    }

    fn dbg_cached(&self, key: &str) -> Option<DIType<'ctx>> {
        self.debug.as_ref()?.compound_ty.get(key).copied()
    }

    fn dbg_scope(&self) -> Option<(DIScope<'ctx>, DIFile<'ctx>)> {
        let d = self.debug.as_ref()?;
        Some((d.unit.as_debug_info_scope(), d.unit.get_file()))
    }

    /// Size of a value of type `t` inside a struct, array slot or payload slot.
    /// Computed here because a placeholder type has no size to ask for.
    fn dbg_value_bits(t: QiType) -> u64 {
        if t == QiType::Bool {
            8
        } else {
            64
        }
    }

    fn dbg_make_struct(
        &mut self,
        name: &str,
        unique_id: &str,
        size: u64,
        align: u32,
        members: &[Member<'ctx>],
        is_union: bool,
    ) -> Option<DIType<'ctx>> {
        let (scope, file) = self.dbg_scope()?;
        let gen = &self.debug.as_ref()?.gen;
        let members: Vec<DIType<'ctx>> = members
            .iter()
            .map(|m| {
                gen.create_member_type(
                    scope,
                    &m.name,
                    file,
                    0,
                    m.size,
                    0,
                    m.offset,
                    DIFlagsConstants::PUBLIC,
                    m.ty,
                )
                .as_type()
            })
            .collect();
        let flags = DIFlagsConstants::PUBLIC;
        let made = if is_union {
            gen.create_union_type(
                scope, name, file, 0, size, align, flags, &members, 0, unique_id,
            )
        } else {
            gen.create_struct_type(
                scope, name, file, 0, size, align, flags, None, &members, 0, None, unique_id,
            )
        };
        Some(made.as_type())
    }

    /// Builds `reference -> struct` for a heap object. `members` runs while a placeholder
    /// stands in for the result, so it may describe types that lead back to this one.
    fn dbg_heap_object(
        &mut self,
        key: String,
        name: &str,
        size: u64,
        align: u32,
        members: impl FnOnce(&mut Self) -> Option<Vec<Member<'ctx>>>,
    ) -> Option<DIType<'ctx>> {
        if let Some(t) = self.dbg_cached(&key) {
            return Some(t);
        }
        // SAFETY: the placeholder is replaced on every path below, before `finalize`, and the
        // only copy outside the metadata graph is the cache entry overwritten right after.
        let placeholder = unsafe {
            self.debug
                .as_ref()?
                .gen
                .create_placeholder_derived_type(self.ctx)
        };
        self.debug
            .as_mut()?
            .compound_ty
            .insert(key.clone(), placeholder.as_type());

        let members = members(self).unwrap_or_default();
        let body =
            self.dbg_make_struct(name, &format!("qi.{key}"), size, align, &members, false)?;
        let d = self.debug.as_mut()?;
        let reference = d.gen.create_reference_type(body, DW_TAG_REFERENCE_TYPE);
        unsafe {
            d.gen
                .replace_placeholder_derived_type(placeholder, reference)
        };
        d.compound_ty.insert(key, reference.as_type());
        Some(reference.as_type())
    }

    /// Struct: one member per field, with offsets taken from the target's data layout.
    fn dbg_struct_type(&mut self, idx: u32) -> Option<DIType<'ctx>> {
        let (name, field_name, field_types) = {
            let info = self.symbol.struct_info(idx)?;
            (
                info.name.clone(),
                info.field_name.clone(),
                info.field_types.clone(),
            )
        };
        if field_name.len() != field_types.len() {
            return self.dbg_opaque_ptr();
        }
        let st = self.get_struct_llvm(idx).ok()?;
        let (size, align) = self.dbg_layout(&st);
        self.dbg_heap_object(format!("s{idx}"), &name, size, align, |b| {
            field_name
                .into_iter()
                .zip(field_types)
                .enumerate()
                .map(|(i, (name, t))| {
                    Some(Member {
                        name,
                        ty: b.dbg_type_or_opaque(t)?,
                        size: Self::dbg_value_bits(t),
                        offset: b.dbg_field_offset(st, i as u32) * 8,
                    })
                })
                .collect()
        })
    }

    /// Array: `{ 长度, 首元素 }`. Elements follow the length, 8 bytes each, or 1 for `布尔`
    /// (see `elem_slot_ptr_dyn`).
    fn dbg_array_type(&mut self, e: ElemType) -> Option<DIType<'ctx>> {
        let elem = e.scalar();
        let name = self.dbg_type_name(QiType::Array(e));
        self.dbg_heap_object(format!("a{e:?}"), &name, 128, 64, |b| {
            Some(vec![
                Member {
                    name: "长度".into(),
                    ty: b.dbg_scalar_type(QiType::Int)?,
                    size: 64,
                    offset: 0,
                },
                Member {
                    name: "首元素".into(),
                    ty: b.dbg_type_or_opaque(elem)?,
                    size: Self::dbg_value_bits(elem),
                    offset: 64,
                },
            ])
        })
    }

    /// Dictionary: opaque storage plus a zero-length `条目` member carrying `{ 键: K, 值: V }`.
    fn dbg_dict_type(&mut self, t: QiType) -> Option<DIType<'ctx>> {
        let (k, v) = t.dict_key_val()?;
        let name = self.dbg_type_name(t);
        let key = format!("d{k:?}.{v:?}");
        let entry_id = format!("qi.{key}.entry");
        // LLDB refuses to take the address of a zero-size object, so claim one word.
        self.dbg_heap_object(key, &name, 64, 64, |b| {
            let mut slots = Vec::with_capacity(2);
            for (name, e, offset) in [("键", k, 0), ("值", v, 64)] {
                slots.push(Member {
                    name: name.into(),
                    ty: b.dbg_type_or_opaque(e.scalar())?,
                    size: Self::dbg_value_bits(e.scalar()),
                    offset,
                });
            }
            let entry =
                b.dbg_make_struct(&format!("{name}·条目"), &entry_id, 128, 64, &slots, false)?;
            Some(vec![b.dbg_type_carrier("条目", entry, 0)?])
        })
    }

    /// A zero-length array member: it makes `ty` reachable from the parent type while
    /// reading no memory.
    fn dbg_type_carrier(
        &mut self,
        name: &str,
        ty: DIType<'ctx>,
        offset: u64,
    ) -> Option<Member<'ctx>> {
        let array =
            self.debug
                .as_ref()?
                .gen
                .create_array_type(ty, 0, 64, std::slice::from_ref(&(0..0)));
        Some(Member {
            name: name.into(),
            ty: array.as_type(),
            size: 0,
            offset,
        })
    }

    /// The tag as DW_TAG_enumeration_type, so LLDB prints `绿` rather than `2`.
    fn dbg_enum_tag(&mut self, idx: u32) -> Option<DIType<'ctx>> {
        let key = format!("e{idx}");
        if let Some(t) = self.dbg_cached(&key) {
            return Some(t);
        }
        let name = self.dbg_type_name(QiType::Enum(idx));
        let variants: Vec<(String, i64)> = self
            .symbol
            .enum_def
            .get(idx as usize)?
            .variant
            .iter()
            .map(|v| (v.name.clone(), v.tag))
            .collect();
        let underlying = self.dbg_scalar_type(QiType::Int)?;
        let (scope, file) = self.dbg_scope()?;
        let d = self.debug.as_mut()?;
        let items: Vec<_> = variants
            .iter()
            .map(|(name, tag)| d.gen.create_enumerator(name, *tag, false))
            .collect();
        let t = d
            .gen
            .create_enumeration_type(scope, &name, file, 0, 64, 64, &items, underlying)
            .as_type();
        d.compound_ty.insert(key, t);
        Some(t)
    }

    /// Boxed enum: `{ 标记, 载荷0.. }` with payload slots as raw 64-bit values, plus a
    /// zero-length `变体` union holding the real payload types of each variant.
    fn dbg_boxed_enum_type(&mut self, idx: u32) -> Option<DIType<'ctx>> {
        let (slot_count, variants) = {
            let info = self.symbol.enum_def.get(idx as usize)?;
            let variants: Vec<(String, Vec<QiType>)> = info
                .variant
                .iter()
                .filter(|v| !v.payload.is_empty())
                .map(|v| (v.name.clone(), v.payload.clone()))
                .collect();
            (info.max_payload_slots as u64, variants)
        };
        let name = self.dbg_type_name(QiType::BoxedEnum(idx));
        let size = (slot_count + 1) * 64;
        self.dbg_heap_object(format!("be{idx}"), &name, size, 64, |b| {
            let mut members = vec![Member {
                name: "标记".into(),
                ty: b.dbg_enum_tag(idx)?,
                size: 64,
                offset: 0,
            }];
            for i in 0..slot_count {
                members.push(Member {
                    name: format!("载荷{i}"),
                    ty: b.dbg_scalar_type(QiType::Int)?,
                    size: 64,
                    offset: (i + 1) * 64,
                });
            }
            let mut cases = Vec::with_capacity(variants.len());
            for (vi, (variant, payload)) in variants.into_iter().enumerate() {
                let mut slots = Vec::with_capacity(payload.len());
                for (i, t) in payload.into_iter().enumerate() {
                    slots.push(Member {
                        name: i.to_string(),
                        ty: b.dbg_type_or_opaque(t)?,
                        size: Self::dbg_value_bits(t),
                        offset: i as u64 * 64,
                    });
                }
                let id = format!("qi.be{idx}.v{vi}");
                let size = slots.len() as u64 * 64;
                let ty =
                    b.dbg_make_struct(&format!("{name}·{variant}"), &id, size, 64, &slots, false)?;
                cases.push(Member {
                    name: variant,
                    ty,
                    size,
                    offset: 0,
                });
            }
            let id = format!("qi.be{idx}.v");
            let cases = b.dbg_make_struct(
                &format!("{name}·变体"),
                &id,
                slot_count * 64,
                64,
                &cases,
                true,
            )?;
            members.push(b.dbg_type_carrier("变体", cases, 64)?);
            Some(members)
        })
    }

    /// (size in bits, alignment in bits); 64/64 without target data (unit tests only).
    fn dbg_layout(&self, t: &dyn inkwell::types::AnyType<'ctx>) -> (u64, u32) {
        match self.target_data.as_ref() {
            Some(td) => (td.get_bit_size(t), td.get_abi_alignment(t) * 8),
            None => (64, 64),
        }
    }

    /// Byte offset of field `i`; `i * 8` without target data.
    fn dbg_field_offset(&self, st: inkwell::types::StructType<'ctx>, i: u32) -> u64 {
        match self.target_data.as_ref() {
            Some(td) => td.offset_of_element(&st, i).unwrap_or((i as u64) * 8),
            None => (i as u64) * 8,
        }
    }

    /// Untyped pointer, for values whose layout is private to the runtime.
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
