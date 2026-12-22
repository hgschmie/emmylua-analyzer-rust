//! A key yielded by a standard table iterator identifies an existing entry.
use super::{SemanticModel, computed_effects, computed_guard};
use crate::semantic_db::flow::LuaClosureId;
use crate::{LuaMemberKey, LuaType, SemanticId};
use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaAstToken, LuaExpr, LuaForRangeStat, LuaForStat, LuaGotoStat,
    LuaIndexExpr, LuaIndexKey, LuaTableExpr, UnaryOperator,
};
use rowan::TextSize;

pub(super) fn entry_type(
    model: &SemanticModel,
    index: &LuaIndexExpr,
    offset: TextSize,
) -> Option<LuaType> {
    let owner = existing_entry_owner(model, index, offset)?;
    let base = match model.type_of_expr(index.get_syntax_id()) {
        LuaType::Unknown => match &owner {
            LuaType::Array(array) => array.get_base().clone(),
            LuaType::Generic(table)
                if table.get_base_type_id() == crate::LuaTypeDeclId::global("table") =>
            {
                table.get_params().get(1)?.clone()
            }
            _ => return None,
        },
        ty => ty,
    };
    Some(super::remove_type(base, &LuaType::Nil))
}

/// Return the collection type if this iteration guarantees the entry exists.
fn existing_entry_owner(
    model: &SemanticModel,
    index: &LuaIndexExpr,
    offset: TextSize,
) -> Option<LuaType> {
    let LuaIndexKey::Expr(LuaExpr::NameExpr(key)) = index.get_index_key()? else {
        return None;
    };
    let key_id = model.resolve_name(key.get_position())?;
    let prefix = index.get_prefix_expr()?;
    let collection = computed_guard::access(model, &prefix)?;
    let expected = computed_guard::access(model, &LuaExpr::IndexExpr(index.clone()))?;
    let closure = LuaClosureId::from_node(index.syntax());
    for loop_stat in index.ancestors::<LuaForRangeStat>() {
        if LuaClosureId::from_node(loop_stat.syntax()) != closure {
            break;
        }
        let first = loop_stat.get_var_name_list().next()?;
        if model.decl_by_offset(first.get_position()).as_ref() != Some(&key_id) {
            continue;
        }
        let body = loop_stat.get_block()?;
        if !body.get_range().contains(offset) {
            continue;
        }
        let mut iterators = loop_stat.get_expr_list();
        let LuaExpr::CallExpr(call) = iterators.next()? else {
            return None;
        };
        if iterators.next().is_some() {
            return None;
        }
        let LuaExpr::NameExpr(callee) = call.get_prefix_expr()? else {
            return None;
        };
        let name = callee.get_name_text()?;
        if !matches!(name.as_str(), "pairs" | "ipairs") {
            return None;
        }
        // A local/custom pairs, or a custom lexical environment, has no such contract.
        if computed_guard::reference(model, &callee) != Some(SemanticId::name(name.clone().into()))
        {
            return None;
        }
        let declarations = model.global_decls_named_primary(name.as_str());
        if declarations.is_empty()
            || declarations.iter().any(|decl| {
                !matches!(decl,
            SemanticId::Decl(id) if model.is_std_file(id.file_id))
            })
        {
            return None;
        }
        let args = call.get_args_list()?;
        let mut args = args.get_args();
        let argument = args.next()?;
        if args.next().is_some()
            || computed_guard::access(model, &argument).as_ref() != Some(&collection)
        {
            return None;
        }
        let owner = model.type_of_expr_at(prefix.get_syntax_id(), offset);
        // A literal initializer can hide the declared dictionary type.
        // Require both a plain table at runtime and a standard collection
        // contract, including the checks for custom iteration below.
        let owner = if matches!(owner, LuaType::TableConst(_)) {
            if super::metatable::may_have_write_metatable(model, &prefix) {
                return None;
            }
            model.type_of_expr(prefix.get_syntax_id())
        } else {
            owner
        };
        if !computed_guard::ordinary_collection(model,&owner)
            || model.member_infos(&owner).iter().any(|member| {
                matches!(&member.key,
                LuaMemberKey::Name(name) if matches!(name.as_str(), "__pairs" | "__ipairs" | "__index"))
            })
        {
            return None;
        }
        if computed_effects::iteration_conflicts(model, &expected, body.syntax(), offset) {
            return None;
        }
        return Some(owner);
    }
    None
}

/// Match a positive integer start and an array length with an implicit unit step.
fn bounded_array(loop_stat: &LuaForStat) -> Option<LuaExpr> {
    let mut bounds = loop_stat.get_iter_expr();
    let LuaExpr::LiteralExpr(start) = bounds.next()? else {
        return None;
    };
    let LuaType::IntegerConst(first) = super::literal_type(&start)? else {
        return None;
    };
    if first < 1 {
        return None;
    }
    let LuaExpr::UnaryExpr(limit) = bounds.next()? else {
        return None;
    };
    if limit.get_op_token()?.get_op() != UnaryOperator::OpLen {
        return None;
    }
    if bounds.next().is_some() {
        return None;
    }
    limit.get_expr()
}

/// A numeric loop can establish that a dense array field contains the current
/// index. Preserve this fact across calls unless a conflicting effect is visible.
pub(super) fn bounded_field_element(
    model: &SemanticModel,
    index: &LuaIndexExpr,
    prefix: &LuaExpr,
    offset: TextSize,
) -> Option<LuaType> {
    let LuaIndexKey::Expr(LuaExpr::NameExpr(key)) = index.get_index_key()? else {
        return None;
    };
    // Only the innermost numeric loop can establish this bound.
    let loop_stat = index.ancestors::<LuaForStat>().next()?;
    if LuaClosureId::from_node(loop_stat.syntax()) != LuaClosureId::from_node(index.syntax()) {
        return None;
    }
    let array_expr = bounded_array(&loop_stat)?;
    let loop_var_decl = model.decl_by_offset(loop_stat.get_var_name()?.get_position())?;
    let key_decl = model.resolve_name(key.get_position())?;
    let path = computed_guard::access(model, prefix)?;
    let limit_path = computed_guard::access(model, &array_expr)?;
    if loop_var_decl != key_decl || path != limit_path {
        return None;
    }
    if !matches!(path.root, SemanticId::Decl(_))
        || !matches!(
            path.parts.as_slice(),
            [computed_guard::Part::Member(LuaMemberKey::Name(_))]
        )
    {
        return None;
    }
    let LuaType::Array(array) = model.type_of_expr_at(prefix.get_syntax_id(), offset) else {
        return None;
    };
    let body = loop_stat.get_block()?;
    let end = body.get_range().end();
    let expected = computed_guard::access(model, &LuaExpr::IndexExpr(index.clone()))?;
    // iteration_conflicts checks nested loops for reads that repeat after a clear.
    // Reject goto because a jump can repeat a read without a loop.
    if !body.get_range().contains(offset)
        || body.descendants::<LuaGotoStat>().next().is_some()
        || computed_effects::iteration_conflicts(model, &expected, body.syntax(), offset)
        || computed_effects::calls_conflict(model, &expected, body.syntax(), end)
    {
        return None;
    }
    // Lua evaluates the length once. A later write could shrink the array
    // below that limit and invalidate reads on subsequent iterations.
    for assign in body.descendants::<LuaAssignStat>() {
        if assign.get_range().end() <= offset {
            continue;
        }
        for target in assign.get_var_and_expr_list().0 {
            // Clearing the current slot after reading it cannot affect the
            // next iteration. All other possible replacements invalidate it.
            let Some(expr) = LuaExpr::cast(target.syntax().clone()) else {
                // We cannot rule out a write to the array.
                return None;
            };
            if computed_guard::access(model, &expr).as_ref() == Some(&expected) {
                continue;
            }
            if computed_effects::write_conflicts(model, &expected, &target, end)
                && !writes_separate_table(model, &expr, &expected)
            {
                return None;
            }
        }
    }
    Some(array.get_base().clone())
}

/// An output map such as result.by_id[record.items[i].id] can have a
/// complex key. Require a separate local allocation for the destination.
fn writes_separate_table(
    model: &SemanticModel,
    expr: &LuaExpr,
    expected: &computed_guard::Access,
) -> bool {
    let LuaExpr::IndexExpr(target) = expr else {
        return false;
    };
    let Some(parent) = target.get_prefix_expr() else {
        return false;
    };
    let Some(path) = computed_guard::access(model, &parent) else {
        return false;
    };
    if expected.depends_on(&path.root) {
        return false;
    }
    let Some(facts) = model.file_facts() else {
        return false;
    };
    let Some(decl) = facts.decl_by_id(&path.root) else {
        return false;
    };
    if !decl.kind.is_local() || path.parts.len() > 1 {
        return false;
    }
    let Some(initializer) = decl.value_expr_syntax else {
        return false;
    };
    let Some(chunk) = model.chunk() else {
        return false;
    };
    // A declared type may hide the literal origin. When the type cannot
    // establish it, check the initializer and rule out later aliases below.
    let destination = model.type_of_expr_at(parent.get_syntax_id(), parent.get_position());
    let fresh = match (destination, path.parts.as_slice()) {
        (LuaType::TableConst(origin), _) => {
            origin.file_id == model.file_id()
                && initializer.get_range().contains_range(origin.value)
        }
        (_, [computed_guard::Part::Member(LuaMemberKey::Name(name))]) => initializer
            .to_node_from_root(chunk.syntax())
            .and_then(LuaTableExpr::cast)
            .is_some_and(|table| has_fresh_field(&table, name.as_str())),
        _ => false,
    };
    if !fresh {
        return false;
    }
    // references_to excludes the declaration itself and covers its visibility
    // range. Even a fresh field could escape or be replaced through another use.
    facts.references_to(decl).all(|usage| {
        let Some(name) = usage.to_node_from_root(chunk.syntax()) else {
            return false;
        };
        let Some(field) = index_with_prefix(&name) else {
            return false;
        };
        if path.parts.is_empty() {
            // Indexing the output table cannot replace the table itself.
            return true;
        }
        // A field containing the output table must not escape or be replaced.
        index_with_prefix(field.syntax()).is_some() || used_by_pairs_loop(model, &field)
    })
}

/// Accept only constructors with bare named keys. The destination must
/// occur exactly once and its value must be a table literal.
fn has_fresh_field(table: &LuaTableExpr, name: &str) -> bool {
    let mut found = false;
    for field in table.get_fields() {
        let Some(LuaIndexKey::Name(key)) = field.get_field_key() else {
            return false;
        };
        if key.get_name_text() == name {
            if found || !matches!(field.get_value_expr(), Some(LuaExpr::TableExpr(_))) {
                return false;
            }
            found = true;
        }
    }
    found
}

fn index_with_prefix(node: &emmylua_parser::LuaSyntaxNode) -> Option<LuaIndexExpr> {
    let index = node.parent().and_then(LuaIndexExpr::cast)?;
    (index.get_prefix_expr()?.syntax() == node).then_some(index)
}

/// Iterating over an output map with standard pairs does not expose the map
/// itself as a loop value. Other calls could capture it or return it.
fn used_by_pairs_loop(model: &SemanticModel, field: &LuaIndexExpr) -> bool {
    let Some(stat) = field.ancestors::<LuaForRangeStat>().next() else {
        return false;
    };
    let mut iter = stat.get_expr_list();
    let Some(LuaExpr::CallExpr(call)) = iter.next() else {
        return false;
    };
    let Some(LuaExpr::NameExpr(callee)) = call.get_prefix_expr() else {
        return false;
    };
    let Some(args) = call.get_args_list() else {
        return false;
    };
    let mut args = args.get_args();
    let Some(arg) = args.next() else {
        return false;
    };
    if iter.next().is_some()
        || args.next().is_some()
        || arg.syntax() != field.syntax()
        || computed_guard::reference(model, &callee) != Some(SemanticId::name("pairs".into()))
    {
        return false;
    }
    let definitions = model.global_decls_named_primary("pairs");
    !definitions.is_empty()
        && definitions
            .iter()
            .all(|id| matches!(id, SemanticId::Decl(decl_id) if model.is_std_file(decl_id.file_id)))
}

#[cfg(test)]
mod tests {
    use crate::{DiagnosticCode, VirtualWorkspace};

    fn check(body: &str, safe: bool) {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let source = format!(
            r#"
---@class Entry
---@field value integer
---@class State
---@field rows Entry[]
---@param state State
---@param other State
---@param other_key integer
local function test(state, other, other_key)
{body}
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
            safe,
            "{body}"
        );
    }

    #[test]
    fn iterator_entry_guarantees_existing_value() {
        for iterator in ["pairs", "ipairs"] {
            for body in [
                "print(state.rows[key].value)",
                "local value = state.rows[key]; print(value.value)",
                "if other_key > 0 then print(state.rows[key].value) end",
                "opaque(); state.rows[key].value = 1; print(state.rows[key].value)",
            ] {
                check(
                    &format!("for key, value in {iterator}(state.rows) do {body} end"),
                    true,
                );
            }
        }
    }

    #[test]
    fn iterator_entry_expires_on_visible_conflicts() {
        for body in [
            "key = other_key; print(state.rows[key].value)",
            "state = other; print(state.rows[key].value)",
            "state.rows = {}; print(state.rows[key].value)",
            "state.rows[key] = nil; print(state.rows[key].value)",
            "local alias = state.rows; alias[key] = nil; print(state.rows[key].value)",
            "rawset(state.rows, key, nil); print(state.rows[key].value)",
            "local function clear() state.rows[key] = nil end; clear(); print(state.rows[key].value)",
            "if other_key > 0 then state.rows[key] = nil end; print(state.rows[key].value)",
            "print(other.rows[key].value)",
            "local key = other_key; print(state.rows[key].value)",
            "local function later() print(state.rows[key].value) end",
            "while other_key > 0 do print(state.rows[key].value); state.rows[key] = nil end",
        ] {
            check(
                &format!("for key, value in pairs(state.rows) do {body} end"),
                false,
            );
        }
    }

    #[test]
    fn iterator_entry_rejects_custom_iterators_and_outside_reads() {
        for source in [
            "print(state.rows[other_key].value)",
            "for key in pairs(state.rows) do end; print(state.rows[other_key].value)",
            "local pairs = function(t) return next, t end; for key in pairs(state.rows) do print(state.rows[key].value) end",
            "for key in custom(state.rows) do print(state.rows[key].value) end",
            "pairs = function(t) return next, t end; for key in pairs(state.rows) do print(state.rows[key].value) end",
            "local _ENV = {}; for key in pairs(state.rows) do print(state.rows[key].value) end",
        ] {
            check(source, false);
        }
    }

    #[test]
    fn custom_pairs_metamethod_does_not_guarantee_entry() {
        use emmylua_parser::{LuaAstNode, LuaIndexExpr};
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file = ws.def(
            r#"
        ---@class Custom: { [integer]: Entry? }
        ---@field __pairs fun(): function, table, nil
        ---@class Entry
        ---@field value integer
        ---@param rows Custom
        local function test(rows)
            for key in pairs(rows) do print(rows[key].value) end
        end
        "#,
        );
        let model = ws.analysis.semantic_model(file);
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .find(|index| index.syntax().text() == "rows[key]")
            .unwrap();
        assert!(super::entry_type(&model, &index, index.get_position()).is_none());
    }

    #[test]
    fn fixed_iterator_entries_survive_computed_child_writes() {
        check(
            "for key in pairs(state.rows) do state.rows[key][other_key + 1] = 2; print(state.rows[key].value) end",
            true,
        );
    }

    #[test]
    fn fixed_iterator_entries_reject_a_declared_proxy() {
        use emmylua_parser::{LuaAstNode, LuaIndexExpr};
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file = ws.def(
            r#"
---@class Proxy
---@field __pairs fun(): function
---@class Box
---@field rows Proxy
local box={}
box.rows = { [1]={} }
for k in pairs(box.rows) do print(box.rows[k]) end
"#,
        );
        let model = ws.analysis.semantic_model(file);
        let index = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .find(|e| e.syntax().text() == "box.rows[k]")
            .unwrap();
        assert!(super::existing_entry_owner(&model, &index, index.get_position()).is_none());
    }

    #[test]
    fn fixed_iterator_entries_allow_writes_below_the_entry() {
        use emmylua_parser::{LuaAstNode, LuaIndexExpr};
        for (change, safe) in [
            ("", true),
            ("c.rows[key] = nil", false),
            (
                "local t=c.rows; setmetatable(t, {__pairs = function() end})",
                false,
            ),
            (
                "local function clear() c.rows[key]=nil; return 1 end; c.rows[key][clear()]=1",
                false,
            ),
            ("setmetatable(c.rows, {__pairs = function() end})", false),
            ("c.rows = {}", false),
            ("key = 3", false),
            ("rawset(c.rows, key, nil)", false),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let file = ws.def(&format!(
                r#"
---@class Container
---@field rows table<integer, number[]>
local c = {{}}
c.rows = {{ [1]={{}}, [2]={{}} }}
for key in pairs(c.rows) do
    {change}
    for i = 1, 5, 2 do
        c.rows[key][i] = 1
        c.rows[key][i+1] = 2
    end
end
"#
            ));
            let model = ws.analysis.semantic_model(file);
            // Select the access inside the second child assignment.
            let index = model
                .chunk()
                .unwrap()
                .descendants::<LuaIndexExpr>()
                .filter(|e| e.syntax().text() == "c.rows[key]")
                .last()
                .unwrap();
            assert_eq!(
                super::entry_type(&model, &index, index.get_position()).is_some(),
                safe,
                "{change}"
            );
        }
    }
}

#[cfg(test)]
mod strict_dictionary_tests {
    use crate::{DiagnosticCode, VirtualWorkspace};
    #[test]
    fn iterator_facts_work_with_strict_dictionary_reads() {
        for strict in [false, true] {
            for (body, guarded) in [
                (
                    "for train_id in pairs(dispatcher.Deliveries) do print(dispatcher.Deliveries[train_id].count) end",
                    true,
                ),
                (
                    "for train_id in pairs(dispatcher.Deliveries) do opaque(); dispatcher.Deliveries[train_id].count = 1 end",
                    true,
                ),
                (
                    "for train_id in pairs(dispatcher.Deliveries) do dispatcher.Deliveries[train_id] = nil; print(dispatcher.Deliveries[train_id].count) end",
                    false,
                ),
                ("print(dispatcher.Deliveries[1].count)", false),
            ] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let mut config = ws.get_emmyrc();
                config.strict.table_index = strict;
                ws.update_emmyrc(config);
                let source = format!(
                    r#"
                ---@class Delivery
                ---@field count integer
                ---@class Dispatcher
                ---@field Deliveries table<integer,Delivery>
                ---@param dispatcher Dispatcher
                local function test(dispatcher)
                    {body}
                end
                "#
                );
                assert_eq!(
                    ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
                    !strict || guarded,
                    "strict={strict}: {body}"
                );
            }
        }
    }
}
