//! Effect boundaries shared by computed-access guards and definite assignments.
//!
//! Opaque calls preserve facts (as ordinary local narrowing does). Visible writes
//! and known mutators still invalidate them; this is not a purity guarantee.
use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaCallExpr, LuaExpr, LuaIndexExpr, LuaIndexKey, LuaNameExpr,
    LuaSyntaxKind, LuaSyntaxNode, LuaVarExpr,
};
use rowan::TextSize;

use crate::{LuaMemberKey, LuaType, SemanticId};

use super::{
    SemanticModel,
    computed_guard::{Access, Part, access, reference},
};

pub(super) fn write_conflicts(
    model: &SemanticModel,
    expected: &Access,
    var: &LuaVarExpr,
    before: TextSize,
) -> bool {
    match var {
        LuaVarExpr::NameExpr(name) => {
            name.get_name_text().as_deref() == Some("_ENV")
                || reference(model, name).is_some_and(|decl| expected.depends_on(&decl))
        }
        LuaVarExpr::IndexExpr(index) => {
            if writes_disjoint_field(model, expected, index) {
                return false;
            }
            // A computed child key such as i + 1 need not be stable when the
            // container itself is the guarded entry: rows[key][i + 1] = value.
            if index
                .get_prefix_expr()
                .and_then(|parent| access(model, &parent))
                .as_ref()
                == Some(expected)
            {
                return false;
            }
            let Some(target) = access(model, &LuaExpr::IndexExpr(index.clone())) else {
                return true;
            };
            // Changing a key's fields changes the identity of the guarded access.
            if key_write_conflicts(expected, &target) {
                return true;
            }
            // Updating a child does not remove the guarded parent container.
            if expected.root == target.root
                && target.parts.len() > expected.parts.len()
                && target.parts.starts_with(&expected.parts)
            {
                return false;
            }
            // A direct write into a fresh, unescaped local table cannot alias it.
            !(target.parts.len() == 1
                && !expected.depends_on(&target.root)
                && fresh_unescaped_table(model, &target, before))
        }
    }
}

/// Return true if this string-keyed write cannot change the guarded path, even through an alias.
/// Globals may themselves be replaced by a write through an alias of _ENV.
fn writes_disjoint_field(model: &SemanticModel, expected: &Access, index: &LuaIndexExpr) -> bool {
    if !matches!(expected.root, SemanticId::Decl(_)) {
        return false;
    }
    let Some(field) = index.get_index_key() else {
        return false;
    };
    let field_name = match &field {
        LuaIndexKey::Name(name) => std::borrow::Cow::Borrowed(name.get_name_text()),
        LuaIndexKey::String(value) => std::borrow::Cow::Owned(value.get_value()),
        _ => return false,
    };
    // Writing a field cannot replace a local root. For indexed paths, every
    // component must be a different name or a numeric key (distinct in Lua).
    let disjoint = expected.parts.iter().all(|part| match part {
        Part::Member(LuaMemberKey::Name(key)) => key.as_str() != field_name,
        Part::Member(LuaMemberKey::Integer(_)) => true,
        // Only a bare declaration supplies a type for the key itself.
        Part::Key(key) => {
            matches!(key.root, SemanticId::Decl(_))
                && key.parts.is_empty()
                && model
                    .type_of_decl(&key.root)
                    .is_some_and(|ty| ty.is_number())
        }
        _ => false,
    });
    disjoint
        && index.get_prefix_expr().is_some_and(|owner| {
            let ty = model.type_of_expr(owner.get_syntax_id());
            known_table_owner(model, &ty)
                && !super::metatable::may_have_write_metatable(model, &owner)
        })
}

/// An opaque receiver can implement an arbitrary write through a metamethod.
fn known_table_owner(model: &SemanticModel, ty: &LuaType) -> bool {
    match ty {
        LuaType::Array(_)
        | LuaType::Object(_)
        | LuaType::TableConst(_)
        | LuaType::TableGeneric(_)
        | LuaType::Tuple(_) => true,
        LuaType::Ref(id) | LuaType::Def(id) => model
            .type_def_of(id)
            .is_some_and(|def| def.kind == crate::TypeDefKind::Class),
        LuaType::Union(parts) => parts
            .iter()
            .all(|part| part.is_nil() || known_table_owner(model, part)),
        _ => false,
    }
}

fn key_write_conflicts(expected: &Access, target: &Access) -> bool {
    expected.parts.iter().any(|part| match part {
        Part::Key(key) => key.root == target.root || key_write_conflicts(key, target),
        _ => false,
    })
}

fn fresh_unescaped_table(model: &SemanticModel, target: &Access, before: TextSize) -> bool {
    let Some(facts) = model.file_facts() else {
        return false;
    };
    let Some(decl) = facts.decl_by_id(&target.root) else {
        return false;
    };
    if !decl.kind.is_local()
        || model
            .flow_tree()
            .is_none_or(|tree| tree.has_decl_assignment(&target.root))
    {
        return false;
    }
    let Some(chunk) = model.chunk() else {
        return false;
    };
    let Some(value) = decl
        .value_expr_syntax
        .and_then(|ptr| ptr.to_node_from_root(chunk.syntax()))
    else {
        return false;
    };
    if !matches!(LuaExpr::cast(value), Some(LuaExpr::TableExpr(_))) {
        return false;
    }
    // Reading/writing entries is safe. Passing, returning or aliasing the table
    // itself before this point means it can no longer be treated as independent.
    chunk
        .descendants::<LuaNameExpr>()
        .filter(|name| {
            name.get_position() < before && reference(model, name).as_ref() == Some(&target.root)
        })
        .all(|name| {
            name.syntax()
                .parent()
                .and_then(LuaIndexExpr::cast)
                .and_then(|index| index.get_prefix_expr())
                .is_some_and(|prefix| prefix.syntax() == name.syntax())
        })
}

pub(super) fn calls_conflict(
    model: &SemanticModel,
    expected: &Access,
    node: &LuaSyntaxNode,
    before: TextSize,
) -> bool {
    scan(model, expected, node, before, false)
}

pub(super) fn loop_conflicts(
    model: &SemanticModel,
    expected: &Access,
    node: &LuaSyntaxNode,
) -> bool {
    // Include later body writes: they may have run on a preceding iteration.
    scan(model, expected, node, node.text_range().end(), true)
}

/// An iterator establishes existence anew on each iteration. Only preceding
/// effects in its body matter, but a nested loop may already have run its tail.
pub(super) fn iteration_conflicts(
    model: &SemanticModel,
    expected: &Access,
    body: &LuaSyntaxNode,
    before: TextSize,
) -> bool {
    let mut pending = vec![body.clone()];
    while let Some(node) = pending.pop() {
        if node.text_range().start() >= before || node.kind() == LuaSyntaxKind::ClosureExpr.into() {
            continue;
        }
        if matches!(
            node.kind().into(),
            LuaSyntaxKind::ForRangeStat
                | LuaSyntaxKind::ForStat
                | LuaSyntaxKind::WhileStat
                | LuaSyntaxKind::RepeatStat
        ) {
            if loop_conflicts(model, expected, &node) {
                return true;
            }
        } else {
            pending.extend(node.children());
        }
    }
    scan(model, expected, body, before, true)
}

fn scan(
    model: &SemanticModel,
    expected: &Access,
    node: &LuaSyntaxNode,
    before: TextSize,
    writes: bool,
) -> bool {
    let mut pending = vec![node.clone()];
    while let Some(node) = pending.pop() {
        if node.text_range().start() >= before || node.kind() == LuaSyntaxKind::ClosureExpr.into() {
            continue;
        }
        if writes
            && node.text_range().end() <= before
            && let Some(assign) = LuaAssignStat::cast(node.clone())
            && assign
                .get_var_and_expr_list()
                .0
                .iter()
                .any(|var| write_conflicts(model, expected, var, before))
        {
            return true;
        }
        if node.text_range().end() <= before
            && let Some(call) = LuaCallExpr::cast(node.clone())
            && call_conflicts(model, expected, &call)
        {
            return true;
        }
        pending.extend(node.children());
    }
    false
}

fn call_conflicts(model: &SemanticModel, expected: &Access, call: &LuaCallExpr) -> bool {
    let mut pending = vec![expected];
    while let Some(expected) = pending.pop() {
        let keys = expected
            .parts
            .iter()
            .map(|part| match part {
                Part::Member(key) => key.clone(),
                Part::Key(key) => {
                    pending.push(key);
                    LuaMemberKey::None
                }
            })
            .collect();
        // Computed paths retain global names; the shared member-call resolver
        // uses declaration identities. Bridge those representations at this boundary.
        let root = match &expected.root {
            SemanticId::Name(name) => model
                .global_decl(name)
                .unwrap_or_else(|| expected.root.clone()),
            _ => expected.root.clone(),
        };
        let path = (root, keys);
        if super::member_call_effects::calls_conflict_with_path(
            model,
            &path,
            call.syntax(),
            call.get_range().end(),
        ) {
            return true;
        }
    }
    false
}
