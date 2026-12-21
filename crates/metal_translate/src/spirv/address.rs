//! Index memory with 32-bit integers on targets without `shaderInt64`.
//!
//! LLVM writes the indices of a pointer as `i64`, so nearly every shader holds
//! one, though SPIR-V takes an index of any width. Only an integer which does
//! nothing but index is narrowed: a shader which computes with a 64-bit value
//! keeps it, and still needs the capability.
//!
//! FIXME (ACCURACY): SPIR-V reads an index as signed, so a zero-extended index
//! of 2^31 or more changes.

use std::collections::HashSet;

use super::*;
use crate::ir::Instruction;

/// The module with its 64-bit indices narrowed, or `None` if `target` needs no
/// change or there is none to make.
pub(super) fn narrow(module: &Module, target: &TargetProfile) -> Option<Module> {
    if target.shader_int64 {
        return None;
    }
    let mut module = module.clone();
    let mut changed = false;
    for function in &mut module.functions {
        changed |= narrow_function(function);
    }
    changed.then_some(module)
}

fn narrow_function(function: &mut Function) -> bool {
    let only_index = index_only_values(function);
    // An extension of a 32-bit value goes, and its uses take what it extended.
    let mut replaced = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let (Some(result), InstructionKind::Convert { value, .. }) =
            (instruction.result, &instruction.kind)
            && only_index.contains(&result)
        {
            replaced.insert(result, value.clone());
        }
    }
    for value in &only_index {
        function.values[value.0 as usize] = Type::u32();
    }
    let mut changed = !replaced.is_empty();
    for block in &mut function.blocks {
        block.instructions.retain(|it| {
            it.result
                .is_none_or(|result| !replaced.contains_key(&result))
        });
        for instruction in &mut block.instructions {
            for operand in index_operands_mut(instruction, &only_index) {
                let narrowed = match operand {
                    Operand::Value(value) => replaced.get(value).cloned(),
                    _ => narrow_constant(operand),
                };
                if let Some(narrowed) = narrowed {
                    *operand = narrowed;
                    changed = true;
                }
            }
        }
    }
    changed
}

/// The 64-bit values which are a 32-bit value extended, or a choice between
/// such values, and are used for nothing except indexing.
fn index_only_values(function: &Function) -> HashSet<ValueId> {
    let instructions = || function.blocks.iter().flat_map(|block| &block.instructions);
    let mut found: HashSet<ValueId> = instructions()
        .filter_map(|instruction| {
            let result = instruction.result?;
            (is_int64(&function.values[result.0 as usize])
                && matches!(
                    instruction.kind,
                    InstructionKind::Convert { .. } | InstructionKind::Select { .. }
                ))
            .then_some(result)
        })
        .collect();
    // Dropping one value can disqualify a choice it fed, so repeat until
    // nothing more is dropped.
    loop {
        let before = found.len();
        let mut used = HashSet::new();
        for instruction in instructions() {
            let mut indices: Vec<&Operand> = Vec::new();
            match &instruction.kind {
                InstructionKind::BufferAddress { indices: all, .. } => indices.extend(all),
                InstructionKind::ElementAddress { index, .. } => indices.push(index),
                InstructionKind::Select {
                    on_true, on_false, ..
                } if instruction.result.is_some_and(|it| found.contains(&it)) => {
                    indices.extend([on_true, on_false]);
                }
                _ => {}
            }
            for operand in instruction_operands(&instruction.kind) {
                if let Operand::Value(value) = operand {
                    if indices.iter().any(|index| std::ptr::eq(*index, operand)) {
                        used.insert(*value);
                    } else {
                        found.remove(value);
                    }
                }
            }
            let Some(result) = instruction.result.filter(|it| found.contains(it)) else {
                continue;
            };
            let keep = match &instruction.kind {
                InstructionKind::Convert {
                    op: ConvertOp::ZeroExtend | ConvertOp::SignExtend,
                    value,
                } => operand_type(function, value) == Some(Type::u32()),
                InstructionKind::Select {
                    on_true, on_false, ..
                } => [on_true, on_false].into_iter().all(|arm| match arm {
                    Operand::Value(value) => found.contains(value),
                    _ => narrow_constant(arm).is_some(),
                }),
                _ => false,
            };
            if !keep {
                found.remove(&result);
            }
        }
        for block in &function.blocks {
            for operand in terminator_operands(&block.terminator) {
                if let Operand::Value(value) = operand {
                    found.remove(value);
                }
            }
        }
        found.retain(|value| used.contains(value));
        if found.len() == before {
            return found;
        }
    }
}

/// The operands of `instruction` which are indices, or feed one.
fn index_operands_mut<'a>(
    instruction: &'a mut Instruction,
    only_index: &HashSet<ValueId>,
) -> Vec<&'a mut Operand> {
    match &mut instruction.kind {
        InstructionKind::BufferAddress { indices, .. } => indices.iter_mut().collect(),
        InstructionKind::ElementAddress { index, .. } => vec![index],
        InstructionKind::Select {
            on_true, on_false, ..
        } if instruction
            .result
            .is_some_and(|it| only_index.contains(&it)) =>
        {
            vec![on_true, on_false]
        }
        _ => Vec::new(),
    }
}

fn narrow_constant(operand: &Operand) -> Option<Operand> {
    match operand {
        Operand::Integer { ty, value } if is_int64(ty) && *value <= i32::MAX as u64 => {
            Some(Operand::Integer {
                ty: Type::u32(),
                value: *value,
            })
        }
        _ => None,
    }
}

fn is_int64(ty: &Type) -> bool {
    matches!(ty, Type::Int { bits: 64, .. })
}
