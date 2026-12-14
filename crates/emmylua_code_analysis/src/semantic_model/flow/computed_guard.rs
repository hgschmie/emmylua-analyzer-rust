//! Condition facts for stable computed accesses, which have no static member ID.

use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaExpr, LuaIndexExpr, LuaIndexKey, LuaLiteralToken, LuaStat,
    LuaVarExpr, UnaryOperator,
};
use rowan::TextSize;

use super::{SemanticModel, computed_effects};
use crate::semantic_db::def::SemanticId;
use crate::semantic_db::flow::{FlowAntecedent, FlowEffect, FlowId, FlowNodeKind, LuaClosureId};
use crate::{LuaMemberKey, LuaType};

#[derive(PartialEq, Eq)]
pub(super) enum Part {
    Member(LuaMemberKey),
    Key(Box<Access>),
}

#[derive(PartialEq, Eq)]
pub(super) struct Access {
    pub(super) root: SemanticId,
    pub(super) parts: Vec<Part>,
}

impl Access {
    pub(super) fn depends_on(&self, decl: &SemanticId) -> bool {
        &self.root == decl
            || self
                .parts
                .iter()
                .any(|part| matches!(part, Part::Key(key) if key.depends_on(decl)))
    }
}

pub(super) fn guarded_type(
    model: &SemanticModel,
    index: &LuaIndexExpr,
    offset: TextSize,
) -> Option<LuaType> {
    // Static members already have assignment-aware flow; do not replace their
    // more precise value with the collection's declared element contract.
    if model
        .resolve_member(index)
        .is_some_and(|member| member.member_id.is_some())
    {
        return None;
    }
    let access = access(model, &LuaExpr::IndexExpr(index.clone()))?;
    let prefix = index.get_prefix_expr()?;
    let owner_type = model.type_of_expr_at(prefix.get_syntax_id(), offset);
    // Explicit object fields keep upstream's richer callback and builtin-alias guards.
    if let LuaType::Object(object) = &owner_type
        && (object.get_index_access().is_empty()
            || matches!(access.parts.last(), Some(Part::Member(key)) if object.get_fields().contains_key(key)))
    {
        return None;
    }
    // A computed key can select declared class fields as well as collection entries.
    // Explicit __index handlers can change values between reads and remain excluded.
    match &owner_type {
        LuaType::Array(_) | LuaType::TableGeneric(_) => {}
        LuaType::Generic(generic)
            if generic.get_base_type_id() == crate::LuaTypeDeclId::global("table")
                && model
                    .type_def_of(&generic.get_base_type_id())
                    .is_some_and(|def| model.is_std_file(def.file_id)) => {}
        _ if named_collection(model, &owner_type, true) => {}
        _ => return None,
    }
    // Inherited dictionaries add absence in the read projection. Narrow that
    // contract before deciding whether the guard changed the ordinary value type.
    let inferred = model
        .dictionary_index_type(index, true)
        .unwrap_or_else(|| model.type_of_expr(index.get_syntax_id()));
    let base = match (&inferred, &owner_type) {
        // Recursive element inference can be unknown at a loop/write site. The
        // owner's array contract is still available, as in guarded_index_type.
        (LuaType::Unknown, LuaType::Array(array)) => {
            LuaType::from_vec(vec![array.get_base().clone(), LuaType::Nil])
        }
        _ => inferred,
    };
    if computed_effects::calls_conflict(
        model,
        &access,
        index.ancestors::<LuaStat>().next()?.syntax(),
        offset,
    ) {
        return None;
    }
    let closure = LuaClosureId::from_node(index.syntax());
    let current = model.flow_tree()?.get_flow_id_at(offset)?;
    let narrowed = GuardSearch::new(model, &access, offset, closure).narrow(current, base.clone());
    (narrowed != base).then_some(narrowed)
}

/// Recognize `array[#array + 1]` only when both expressions identify the
/// same ordinary array. A custom length operator can point at an occupied slot.
fn is_sequence_append(model: &SemanticModel, index: &LuaIndexExpr) -> bool {
    let Some(LuaIndexKey::Expr(LuaExpr::BinaryExpr(add))) = index.get_index_key() else {
        return false;
    };
    if !add
        .get_op_token()
        .is_some_and(|op| op.get_op() == BinaryOperator::OpAdd)
    {
        return false;
    }
    let Some((LuaExpr::UnaryExpr(length), LuaExpr::LiteralExpr(one))) = add.get_exprs() else {
        return false;
    };
    if !length
        .get_op_token()
        .is_some_and(|op| op.get_op() == UnaryOperator::OpLen)
        || super::literal_type(&one) != Some(LuaType::IntegerConst(1))
    {
        return false;
    }
    let Some(prefix) = index.get_prefix_expr() else {
        return false;
    };
    let Some(owner) = access(model, &prefix) else {
        return false;
    };
    if length.get_expr().and_then(|expr| access(model, &expr)) != Some(owner) {
        return false;
    }
    let ty = model.type_of_expr(prefix.get_syntax_id());
    matches!(super::remove_type(ty, &LuaType::Nil), LuaType::Array(_))
        && !super::metatable::may_have_write_metatable(model, &prefix)
}

// Search all reaching paths, memoizing joins so nested branches do not duplicate
// work. A cycle or exhausted budget cannot establish a guard.
struct GuardSearch<'a, 'db> {
    model: &'a SemanticModel<'db>,
    access: &'a Access,
    offset: TextSize,
    closure: LuaClosureId,
    initializer: Option<FlowId>,
    remaining: usize,
    memo: hashbrown::HashMap<FlowId, bool>,
    typed_memo: hashbrown::HashMap<(FlowId, LuaType), Option<LuaType>>,
}

impl<'a, 'db> GuardSearch<'a, 'db> {
    fn new(
        model: &'a SemanticModel<'db>,
        access: &'a Access,
        offset: TextSize,
        closure: LuaClosureId,
    ) -> Self {
        Self {
            model,
            access,
            offset,
            closure,
            initializer: None,
            remaining: 256,
            memo: hashbrown::HashMap::new(),
            typed_memo: hashbrown::HashMap::new(),
        }
    }

    fn narrow(&mut self, current: FlowId, base: LuaType) -> LuaType {
        let key = (current, base.clone());
        if let Some(result) = self.typed_memo.get(&key) {
            return result.clone().unwrap_or(base);
        }
        if self.remaining == 0 {
            return base;
        }
        self.remaining -= 1;
        // A backedge cannot establish an older fact. Include incoming filters
        // so a shared predecessor cannot conflate different reaching branches.
        self.typed_memo.insert(key.clone(), None);
        let result = self.narrow_node(current, base.clone()).unwrap_or(base);
        self.typed_memo.insert(key, Some(result.clone()));
        result
    }

    fn narrow_node(&mut self, current: FlowId, mut base: LuaType) -> Option<LuaType> {
        let model = self.model;
        let tree = model.flow_tree()?;
        let chunk = model.chunk()?;
        let node = tree.get_flow_node(current)?;
        let offset = self.offset;
        let access = self.access;
        match &node.kind {
            FlowNodeKind::TrueCondition(ptr) | FlowNodeKind::FalseCondition(ptr) => {
                let condition = ptr.to_node(&chunk)?;
                if LuaClosureId::from_node(condition.syntax()) != self.closure
                    || computed_effects::calls_conflict(model, access, condition.syntax(), offset)
                {
                    return Some(base);
                }
                if condition.get_range().end() <= offset {
                    let truthy = matches!(node.kind, FlowNodeKind::TrueCondition(_));
                    if let Some((target, primitive, keep_matching)) =
                        super::primitive_guard_target(model, &condition, truthy)
                        && self.matches_guard(&target, current)
                    {
                        base =
                            super::filter_type_by_primitive(model, base, &primitive, keep_matching);
                    } else if excludes_nil(&condition, truthy, &|expr| {
                        self.matches_guard(expr, current)
                    }) {
                        base = super::remove_type(base, &LuaType::Nil);
                    }
                }
            }
            FlowNodeKind::Assignment(ptr) => {
                let assignment = ptr.to_node(&chunk)?;
                if assignment.get_range().end() <= offset {
                    if LuaClosureId::from_node(assignment.syntax()) != self.closure
                        || computed_effects::calls_conflict(
                            model,
                            access,
                            assignment.syntax(),
                            offset,
                        )
                    {
                        return Some(base);
                    }
                    let (targets, _) = assignment.get_var_and_expr_list();
                    if targets
                        .iter()
                        .any(|var| computed_effects::write_conflicts(model, access, var, offset))
                    {
                        // An append to a plain sequence fills an absent slot. Even
                        // through an alias it cannot overwrite an existing path.
                        if let [LuaVarExpr::IndexExpr(index)] = targets.as_slice()
                            && is_sequence_append(model, index)
                            && let Some(FlowAntecedent::Single(previous)) = node.antecedent.as_ref()
                        {
                            // Only an already-present value survives an append.
                            let earlier = self.narrow(*previous, base.clone());
                            if !earlier.is_nullable()
                                && !matches!(earlier, LuaType::Any | LuaType::Unknown)
                            {
                                return Some(earlier);
                            }
                        }
                        return Some(base);
                    }
                }
            }
            FlowNodeKind::CallExprStat(ptr) => {
                if computed_effects::calls_conflict(
                    model,
                    access,
                    ptr.to_node(&chunk)?.syntax(),
                    offset,
                ) {
                    return Some(base);
                }
            }
            FlowNodeKind::NamedLabel(_) | FlowNodeKind::ImplFunc(_) => return Some(base),
            FlowNodeKind::Unreachable => return Some(LuaType::Never),
            _ => {}
        }
        for effect in tree.get_flow_effects(current) {
            if let FlowEffect::LoopEntry(syntax) = effect {
                let loop_node = syntax.to_node_from_root(chunk.syntax())?;
                if computed_effects::loop_conflicts(model, access, &loop_node) {
                    return Some(base);
                }
            }
            if let FlowEffect::AssignDecl { decl, value_syntax } = effect {
                if value_syntax.get_range().end() <= offset && access.depends_on(decl) {
                    return Some(base);
                }
                let value = value_syntax.to_node_from_root(chunk.syntax())?;
                if computed_effects::calls_conflict(model, access, &value, offset) {
                    return Some(base);
                }
            }
        }
        match node.antecedent.as_ref() {
            Some(FlowAntecedent::Single(next)) => Some(self.narrow(*next, base)),
            Some(FlowAntecedent::Multiple(id)) => {
                let predecessors = tree.get_multi_antecedents(*id)?;
                if predecessors.is_empty() {
                    return Some(base);
                }
                Some(predecessors.iter().fold(LuaType::Never, |merged, id| {
                    super::merge_types(merged, self.narrow(*id, base.clone()))
                }))
            }
            None => Some(base),
        }
    }

    fn prove(&mut self, current: FlowId) -> bool {
        if let Some(result) = self.memo.get(&current) {
            return *result;
        }
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        // An in-progress node is false: following a loop backedge must not prove
        // its own precondition. Completed shared predecessors are reused.
        self.memo.insert(current, false);
        let result = self.visit(current).unwrap_or(false);
        self.memo.insert(current, result);
        result
    }

    fn visit(&mut self, current: FlowId) -> Option<bool> {
        let model = self.model;
        let tree = model.flow_tree()?;
        let chunk = model.chunk()?;
        let node = tree.get_flow_node(current)?;
        let offset = self.offset;
        let access = self.access;
        match &node.kind {
            FlowNodeKind::TrueCondition(ptr) | FlowNodeKind::FalseCondition(ptr) => {
                let condition = ptr.to_node(&chunk)?;
                if LuaClosureId::from_node(condition.syntax()) != self.closure
                    || computed_effects::calls_conflict(model, access, condition.syntax(), offset)
                {
                    return Some(false);
                }
                if self.initializer.is_none()
                    && condition.get_range().end() <= offset
                    && excludes_nil(
                        &condition,
                        matches!(node.kind, FlowNodeKind::TrueCondition(_)),
                        &|expr| self.matches_guard(expr, current),
                    )
                {
                    return Some(true);
                }
            }
            FlowNodeKind::Assignment(ptr) => {
                let assignment = ptr.to_node(&chunk)?;
                if assignment.get_range().end() <= offset {
                    if LuaClosureId::from_node(assignment.syntax()) != self.closure
                        || computed_effects::calls_conflict(
                            model,
                            access,
                            assignment.syntax(),
                            offset,
                        )
                        || assignment.get_var_and_expr_list().0.iter().any(|var| {
                            computed_effects::write_conflicts(model, access, var, offset)
                        })
                    {
                        return Some(false);
                    }
                }
            }
            FlowNodeKind::CallExprStat(ptr) => {
                if computed_effects::calls_conflict(
                    model,
                    access,
                    ptr.to_node(&chunk)?.syntax(),
                    offset,
                ) {
                    return Some(false);
                }
            }
            FlowNodeKind::NamedLabel(_) | FlowNodeKind::ImplFunc(_) => return Some(false),
            FlowNodeKind::Unreachable => return Some(true),
            _ => {}
        }
        for effect in tree.get_flow_effects(current) {
            if let FlowEffect::LoopEntry(syntax) = effect {
                let loop_node = syntax.to_node_from_root(chunk.syntax())?;
                if computed_effects::loop_conflicts(model, access, &loop_node) {
                    return Some(false);
                }
            }
            if let FlowEffect::AssignDecl { decl, value_syntax } = effect {
                if value_syntax.get_range().end() <= offset && access.depends_on(decl) {
                    return Some(false);
                }
                let value = value_syntax.to_node_from_root(chunk.syntax())?;
                if computed_effects::calls_conflict(model, access, &value, offset) {
                    return Some(false);
                }
            }
        }
        // Check effects first: a sibling initializer may change the lookup key.
        if self.initializer == Some(current) {
            return Some(true);
        }
        match node.antecedent.as_ref()? {
            FlowAntecedent::Single(next) => Some(self.prove(*next)),
            FlowAntecedent::Multiple(id) => {
                let predecessors = tree.get_multi_antecedents(*id)?;
                Some(!predecessors.is_empty() && predecessors.iter().all(|id| self.prove(*id)))
            }
        }
    }

    fn matches_guard(&self, expr: &LuaExpr, current: FlowId) -> bool {
        if access(self.model, expr).as_ref() == Some(self.access) {
            return true;
        }
        self.alias_is_current(expr, current).unwrap_or(false)
    }

    fn alias_is_current(&self, expr: &LuaExpr, current: FlowId) -> Option<bool> {
        let LuaExpr::NameExpr(name) = expr else {
            return None;
        };
        let model = self.model;
        let id = model.resolve_name(name.get_position())?;
        let facts = model.file_facts()?;
        let decl = facts.decl_by_id(&id)?;
        let tree = model.flow_tree()?;
        // Only stable locals have a retained value. Reassignment or deferred
        // execution must not turn a saved reference into a fresh lookup fact.
        if !decl.kind.is_local() || tree.has_decl_assignment(&id) {
            return None;
        }
        let chunk = model.chunk()?;
        let value = LuaExpr::cast(decl.value_expr_syntax?.to_node_from_root(chunk.syntax())?)?;
        if LuaClosureId::from_node(value.syntax()) != self.closure
            || access(model, &value).as_ref() != Some(self.access)
        {
            return None;
        }
        let initializer = tree.decl_position_flow(decl.owner_syntax?.get_range().start())?;
        let mut search = Self::new(model, self.access, self.offset, self.closure);
        search.initializer = Some(initializer);
        // Also prove the source stayed unchanged between capturing the alias
        // and testing it; checking only effects after the guard is insufficient.
        Some(search.prove(current))
    }
}

// Both guard and assignment facts require ordinary collection semantics.
pub(super) fn ordinary_collection(model: &SemanticModel, owner_type: &LuaType) -> bool {
    match &owner_type {
        LuaType::Array(_) | LuaType::TableGeneric(_) => true,
        LuaType::Object(object) => !object.get_index_access().is_empty(),
        LuaType::Generic(generic)
            if generic.get_base_type_id() == crate::LuaTypeDeclId::global("table")
                && model
                    .type_def_of(&generic.get_base_type_id())
                    .is_some_and(|def| model.is_std_file(def.file_id)) =>
        {
            true
        }
        _ => named_collection(model, owner_type, false),
    }
}

// Collection classification is a proof, so partial inherited contracts or
// member enumeration must never enable a guard or assignment fact.
fn named_collection(model: &SemanticModel, owner: &LuaType, allow_declared_fields: bool) -> bool {
    let _query = crate::semantic_model::cache::QueryCacheScope::new(&model.cache);
    let revision = model.cache.borrow().revision();
    let contracts = crate::semantic_model::inherited_index::dictionaries(model, owner);
    if !model.cache.borrow().is_complete(revision) {
        return false;
    }
    let members = model.member_infos(owner);
    let collection = (!contracts.is_empty()
        || (allow_declared_fields && members.iter().any(|member| member.id.is_some())))
        && !members
            .iter()
            .any(|member| member.key == LuaMemberKey::Name("__index".into()));
    collection && model.cache.borrow().is_complete(revision)
}

// Globals use their binding name rather than a particular declaration site.
// Locals retain declaration identity, keeping shadowed names separate.
pub(super) fn reference(
    model: &SemanticModel,
    name: &emmylua_parser::LuaNameExpr,
) -> Option<SemanticId> {
    if let Some(decl) = model.resolve_name(name.get_position())
        && model
            .file_facts()?
            .decl_by_id(&decl)
            .is_some_and(|decl| decl.kind.is_local())
    {
        return Some(decl);
    }
    // A custom lexical environment can change the meaning of a global name.
    if model
        .file_facts()?
        .find_visible_decl_before_offset("_ENV", name.get_position())
        .is_some()
    {
        return None;
    }
    Some(SemanticId::name(name.get_name_text()?.into()))
}

pub(super) fn access(model: &SemanticModel, expr: &LuaExpr) -> Option<Access> {
    match expr {
        LuaExpr::NameExpr(name) => Some(Access {
            root: reference(model, name)?,
            parts: Vec::new(),
        }),
        LuaExpr::IndexExpr(index) => {
            let mut result = access(model, &index.get_prefix_expr()?)?;
            let part = match index.get_index_key()? {
                LuaIndexKey::Name(name) => {
                    Part::Member(LuaMemberKey::Name(name.get_name_text().into()))
                }
                LuaIndexKey::String(string) => {
                    Part::Member(LuaMemberKey::Name(string.get_value().into()))
                }
                LuaIndexKey::Integer(number) => match number.get_number_value() {
                    emmylua_parser::NumberResult::Int(value) => {
                        Part::Member(LuaMemberKey::Integer(value))
                    }
                    _ => return None,
                },
                LuaIndexKey::Expr(expr) => Part::Key(Box::new(access(model, &expr)?)),
                _ => return None,
            };
            result.parts.push(part);
            Some(result)
        }
        LuaExpr::ParenExpr(paren) => access(model, &paren.get_expr()?),
        _ => None,
    }
}

fn excludes_nil(expr: &LuaExpr, truthy: bool, matches: &impl Fn(&LuaExpr) -> bool) -> bool {
    if matches(expr) {
        return truthy;
    }
    match expr {
        LuaExpr::ParenExpr(paren) => paren
            .get_expr()
            .is_some_and(|inner| excludes_nil(&inner, truthy, matches)),
        LuaExpr::UnaryExpr(unary)
            if unary
                .get_op_token()
                .is_some_and(|op| op.get_op() == UnaryOperator::OpNot) =>
        {
            unary
                .get_expr()
                .is_some_and(|inner| excludes_nil(&inner, !truthy, matches))
        }
        LuaExpr::BinaryExpr(binary) => {
            let Some((left, right)) = binary.get_exprs() else {
                return false;
            };
            let Some(op) = binary.get_op_token() else {
                return false;
            };
            let is_nil = |expr: &LuaExpr| matches!(expr, LuaExpr::LiteralExpr(lit) if matches!(lit.get_literal(), Some(LuaLiteralToken::Nil(_))));
            match op.get_op() {
                BinaryOperator::OpEq | BinaryOperator::OpNe => {
                    let non_nil = (op.get_op() == BinaryOperator::OpNe) == truthy;
                    non_nil
                        && ((is_nil(&left) && matches(&right))
                            || (is_nil(&right) && matches(&left)))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod class_field_tests {
    use crate::{DiagnosticCode, VirtualWorkspace};
    fn check(body: &str, safe: bool) {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let src = format!(
            r#"
---@class Record
---@field value integer
---@class Registry
---@field first Record?
---@field second Record?
---@alias Key 'first'|'second'
---@param registry Registry
---@param key Key
---@param other Key
local function f(registry, key, other)
{body}
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &src),
            safe,
            "{body}"
        );
    }
    #[test]
    fn computed_class_fields_keep_matching_guards() {
        for body in [
            "if registry[key] then mutate(); print(registry[key].value) end",
            "if registry[key] then print(registry[key].value) end",
            "local value = registry[key] and registry[key].value",
            "if not (registry[key] and registry[key].value) then return end",
        ] {
            check(body, true);
        }
    }
    #[test]
    fn computed_class_fields_reject_stale_or_different_guards() {
        for body in [
            "print(registry[key].value)",
            "if registry[key] then key = other; print(registry[key].value) end",
            "if registry[key] then print(registry[other].value) end",
            "if registry[key] then registry[key] = nil; print(registry[key].value) end",
        ] {
            check(body, false);
        }
    }
}

#[cfg(test)]
mod effect_boundary_tests {
    use crate::{DiagnosticCode, VirtualWorkspace};

    fn check(body: &str, safe: bool) {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let src = format!(
            r#"
---@param rows integer[][]
---@param key integer
---@param other integer
---@param predicate fun():boolean
local function f(rows, key, other, predicate)
{body}
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &src),
            safe,
            "{body}"
        );
    }

    #[test]
    fn named_writes_on_unknown_receivers_keep_the_guard_barrier() {
        for owner in [
            "any",
            "unknown",
            "T",
            "Opaque",
            "unknown|integer[][]",
            "any|integer[][]",
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let src = format!(
                r#"
                ---@alias Opaque any
                ---@generic T
                ---@param rows integer[][]
                ---@param key integer
                ---@param other {owner}
                local function f(rows, key, other)
                    assert(rows[key])
                    other.clear = true
                    print(rows[key][1])
                end
            "#
            );
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &src),
                "{owner}"
            );
        }
        check(
            "assert(rows[key]); rows[#rows+1] = nil; print(rows[key][1])",
            true,
        );
    }

    #[test]
    fn custom_metatables_and_simultaneous_writes_can_clear_guarded_entries() {
        check(
            "local alias = rows; assert(rows[key]); alias[#alias+1] = nil; print(rows[key][1])",
            true,
        );
        for body in [
            "local alias = rows; setmetatable(alias, {__len = function() return key - 1 end}); assert(rows[key]); alias[#alias+1] = nil; print(rows[key][1])",
            "local alias = rows; setmetatable(alias, {__newindex = function(t) rawset(t, key, nil) end}); assert(rows[key]); alias.clear = true; print(rows[key][1])",
            "setmetatable(rows, {__newindex = function(t) rawset(t, key, nil) end}); local alias = rows; assert(rows[key]); alias.clear = true; print(rows[key][1])",
            "local h = {tbl = rows}; setmetatable(h.tbl, {__newindex = function(t) rawset(t, key, nil) end}); assert(rows[key]); h.tbl.clear = true; print(rows[key][1])",
            "local h = {tbl = rows}; local alias = h.tbl; setmetatable(h.tbl, {__len = function() return key-1 end}); assert(rows[key]); alias[#alias+1] = nil; print(rows[key][1])",
            "assert(rows[key]); rows[#rows+1], rows[key] = {}, nil; print(rows[key][1])",
        ] {
            check(body, false);
        }
    }

    #[test]
    fn asserted_entries_survive_appends_and_named_sibling_writes() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let source = r#"
            ---@class Tier
            ---@field enabled boolean
            ---@field prerequisites? string[]
            ---@param speed Tier[]
            ---@param acceleration Tier[]
            local function f(speed, acceleration)
                for i = 2, 5 do
                    assert(speed[i])
                    assert(speed[i].prerequisites)
                    assert(acceleration[i])
                    assert(acceleration[i].prerequisites)
                    if i < 4 then
                        speed[i].prerequisites[#speed[i].prerequisites + 1] = "previous"
                        acceleration[i].prerequisites[#acceleration[i].prerequisites + 1] = "previous"
                    end
                    speed[i].enabled = true
                    acceleration[i].enabled = true
                end
            end
        "#;
        assert!(ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, source));
        for write in [
            "acceleration[i] = nil",
            "local alias = acceleration; alias[i] = nil",
            "acceleration[i].prerequisites = nil",
            "local alias = acceleration; alias[#speed + 1] = nil",
        ] {
            let body = source.replace("if i < 4 then", &format!("{write}\n if i < 4 then"));
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &body),
                "{write}"
            );
        }
    }

    #[test]
    fn computed_facts_survive_opaque_calls_and_child_writes() {
        for body in [
            "if rows[key] then predicate(); print(rows[key][1]) end",
            "rows[key] = rows[key] or {}; local v = rows[key][other] or predicate() or 0; rows[key][other] = v",
            "if rows[key] then rows[key][other] = nil; print(rows[key][1]) end",
            "if rows[key] then local out = {}; out[other] = 1; print(rows[key][1]) end",
            "if rows[key] then local deferred = function() rows[key] = nil end; print(rows[key][1]) end",
        ] {
            check(body, true);
        }
    }

    #[test]
    fn global_dictionary_initialization_survives_callback() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            r#"
---@class Storage
---@field capacity table<string, table<string, number>?>
---@type Storage
storage = {}
---@param name string
---@param quality string
---@param callback fun():number?
local function capacity(name, quality, callback)
    storage.capacity[name] = storage.capacity[name] or {}
    local value = storage.capacity[name][quality] or callback() or 0
    storage.capacity[name][quality] = value
    return math.floor(value)
end
"#
        ));
    }

    #[test]
    fn computed_facts_cross_nonconflicting_nested_loop() {
        check(
            r#"
local result = {}
for i = 1, 32 do
    if rows[i] and predicate() then
        for id in pairs(rows[i]) do
            if predicate() then result[id] = 1
            else rows[i][id] = nil end
        end
    end
end
return result
"#,
            true,
        );
        check(
            "rows[key] = {}; for id = 1, 10 do rows[key][id] = id end",
            true,
        );
    }

    #[test]
    fn computed_facts_stop_at_visible_conflicts() {
        for body in [
            "if rows[key] then rawset(rows, key, nil); print(rows[key][1]) end",
            "if rows[key] then rows[key][other] = rawset(rows, key, nil); print(rows[key][1]) end",
            "rows[key] = {}; rawset(rows, key, nil); print(rows[key][1])",
            "rows[key] = {}; for i = 1, 10 do print(rows[key][1]); rows[key] = nil end",
            "local function clear() rows[key] = nil end; rows[key] = {}; clear(); print(rows[key][1])",
            "if rows[key] then setmetatable(rows, {}); print(rows[key][1]) end",
            "if rows[key] then local other = {}; other = rows; other[key] = nil; print(rows[key][1]) end",
            "if rows[key] then table.remove(rows, key); print(rows[key][1]) end",
            "local function clear() rows[key] = nil end; if rows[key] then clear(); print(rows[key][1]) end",
            "local clear = function() rows[key] = nil end; if rows[key] then clear(); print(rows[key][1]) end",
            "if rows[key] then (function() rows[key] = nil end)(); print(rows[key][1]) end",
            "if rows[key] then for i = 1, 10 do print(rows[key][1]); rows[key] = nil end end",
            "if rows[key] then for i = 1, 10 do print(rows[key][1]); key = other end end",
            "local alias = rows; if rows[key] then for i = 1, 10 do print(rows[key][1]); alias[key] = nil end end",
            "local out = {}; escape(out); if rows[key] then out[other] = nil; print(rows[key][1]) end",
            "if rows[key] then for i = 1, 10 do print(rows[key][1]); rawset(rows, key, nil) end end",
        ] {
            check(body, false);
        }
    }
}

#[cfg(test)]
mod alias_merge_tests {
    use crate::{DiagnosticCode, VirtualWorkspace};
    fn check(body: &str, safe: bool) {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let src = format!(
            r#"
---@class Row
---@field value number
---@class Owner
---@field rows Row[]
---@param owner Owner
---@param rows Row[]
---@param replacement Row[]
---@param key integer
---@param other integer
---@param flag boolean
local function f(owner, rows, replacement, key, other, flag)
{body}
end
"#
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &src),
            safe,
            "{body}"
        );
    }
    #[test]
    fn computed_alias_guards_reach_original_lookup() {
        for body in [
            "local delivery = rows[key]; if delivery then print(rows[key].value) end",
            "local delivery = rows[key]; if not delivery then return end; print(rows[key].value)",
            "local delivery = rows[key]; if delivery ~= nil then print(rows[key].value) end",
            "local delivery = owner.rows[key]; if delivery then if flag then print('yes') end; print(owner.rows[key].value) end",
            "local delivery = rows[key]; if flag then print('yes') end; if delivery then print(rows[key].value) end",
            "for _, key in pairs({1, 2}) do local delivery = rows[key]; if delivery then if flag then print('yes') end; print(rows[key].value) end end",
        ] {
            check(body, true);
        }
    }
    #[test]
    fn computed_guards_survive_all_merge_paths() {
        for body in [
            "if rows[key] then if flag then print('yes') end; print(rows[key].value) end",
            "if rows[key] then if flag then print('yes') else print('no') end; print(rows[key].value) end",
            "if flag then if not rows[key] then return end else if not rows[key] then return end end; print(rows[key].value)",
        ] {
            check(body, true);
        }
    }
    #[test]
    fn computed_alias_and_merge_guards_reject_stale_facts() {
        for body in [
            "local delivery = rows[key]; rows[key] = nil; if delivery then print(rows[key].value) end",
            "local delivery = rows[key]; key = other; if delivery then print(rows[key].value) end",
            "local delivery = rows[key]; rows = replacement; if delivery then print(rows[key].value) end",
            "local delivery = owner.rows[key]; owner.rows = replacement; if delivery then print(owner.rows[key].value) end",
            "local delivery = rows[key]; delivery = rows[other]; if delivery then print(rows[key].value) end",
            "local delivery = rows[key]; if delivery then if flag then rows[key] = nil end; print(rows[key].value) end",
            "if rows[key] then if flag then key = other end; print(rows[key].value) end",
            "if flag then if not rows[key] then return end end; print(rows[key].value)",
            "local delivery = rows[key]; if delivery then rows[key] = nil; print(rows[key].value) end",
            "local delivery = rows[key]; local function clear() rows[key] = nil end; clear(); if delivery then print(rows[key].value) end",
            "local delivery = rows[key]; rawset(rows, key, nil); if delivery then print(rows[key].value) end",
            "local delivery = rows[key]; if delivery then local later = function() print(rows[key].value) end end",
            "local delivery, key = rows[key], other; if delivery then print(rows[key].value) end",
        ] {
            check(body, false);
        }
    }
    #[test]
    fn computed_merge_search_reuses_shared_predecessors() {
        let branches = "if flag then print('yes') else print('no') end;".repeat(32);
        check(
            &format!("if rows[key] then {branches} print(rows[key].value) end"),
            true,
        );
    }

    #[test]
    fn computed_alias_guard_does_not_hide_later_deletion_of_entry() {
        check(
            "local delivery = rows[key]; if delivery then rows[key] = nil; print(delivery.value) end",
            true,
        );
    }
}

#[cfg(test)]
#[test]
fn computed_collection_classification_rejects_partial_contracts() {
    let mut ws = crate::VirtualWorkspace::new();
    let file=ws.def("---@class Growing<T>: table<string,T>, Growing<T[]>\n---@field label string\n---@class Complete: table<string,integer>");
    let growing = ws.ty("Growing<integer>");
    let complete = ws.ty("Complete");
    let model = ws.analysis.semantic_model(file);
    for _ in 0..2 {
        assert!(!ordinary_collection(&model, &growing));
        assert!(!named_collection(&model, &growing, true));
        assert!(ordinary_collection(&model, &complete));
        assert!(named_collection(&model, &complete, true));
    }
}
