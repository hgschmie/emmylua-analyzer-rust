//! Constructor values and inferred field contracts for whole-table checks.

use std::cell::OnceCell;

use emmylua_parser::{
    BinaryOperator, LuaAssignStat, LuaAstNode, LuaAstToken, LuaCallExpr, LuaClosureExpr, LuaExpr,
    LuaForRangeStat, LuaIndexExpr, LuaLocalStat, LuaSyntaxKind, LuaSyntaxNode, LuaTableExpr,
    UnaryOperator,
};
use hashbrown::HashSet;
use rowan::{TextRange, TextSize};

use super::SemanticModel;
use super::flow::LocalTableFlow;
use super::member::{
    MemberCollectMode, member_infos_all, member_infos_with_key_mode, table_metatable_index_info,
};
use super::table_constructor::{ConstructorValue, TableConstructor, member_key};
use super::type_check::TypeCheckFailReason;
use super::type_eval::expand_alias_branches;
use crate::{InFiled, LuaMemberKey, LuaType, SemanticId, VariadicType};

pub(crate) struct TableValue<'db> {
    model: SemanticModel<'db>,
    identity: InFiled<TextRange>,
    constructor: TableConstructor,
    is_constructor: bool,
    source: Option<(LuaTableExpr, TextRange)>,
    local_flow: OnceCell<Option<LocalTableFlow<'db>>>,

    argument_only: bool,
}

impl<'db> TableValue<'db> {
    pub(crate) fn new(
        model: &SemanticModel<'db>,
        identity: &InFiled<TextRange>,
        expression: Option<&InFiled<TextRange>>,
    ) -> Result<Self, TypeCheckFailReason> {
        let model = model.model_for(identity.file_id);
        let table = model
            .syntax_tree()
            .and_then(|tree| {
                tree.get_red_root()
                    .covering_element(identity.value)
                    .into_node()
            })
            .and_then(LuaTableExpr::cast)
            .ok_or(TypeCheckFailReason::Unresolved)?;
        // A literal inside a call contributes to the call's result.
        let is_constructor = expression.is_some_and(|expr| {
            expr.file_id == identity.file_id
                && expr.value.contains_range(identity.value)
                && !table
                    .ancestors::<LuaCallExpr>()
                    .any(|call| expr.value.contains_range(call.get_range()))
        });
        let argument_only = !is_constructor && table_is_argument_only(&model, &table);
        let constructor = TableConstructor::new(&model, &table);
        let source = expression
            .filter(|expr| !is_constructor && expr.file_id == identity.file_id)
            .map(|expr| (table, expr.value));
        Ok(Self {
            model,
            identity: identity.clone(),
            constructor,
            is_constructor,
            source,
            local_flow: OnceCell::new(),

            argument_only,
        })
    }

    pub(crate) fn is_constructor(&self) -> bool {
        self.is_constructor
    }

    fn own_member_value(
        &self,
        key: &LuaMemberKey,
        check_presence: bool,
    ) -> Result<Option<ConstructorValue<'_>>, TypeCheckFailReason> {
        let initial = self.constructor.member_value(key)?;
        if self.is_constructor {
            return Ok(initial);
        }
        // An unannotated string or boolean can distinguish union alternatives.
        // Keep its literal type when the enclosing table is used only as an argument.
        if self.argument_only
            && let Some(value) = &initial
            && matches!(
                value.typ,
                LuaType::StringConst(_) | LuaType::BooleanConst(_)
            )
            && let Some(expr) = value.expr
            && self.model.file_facts().is_some_and(|facts| {
                facts
                    .member_by_value_syntax(expr.get_syntax_id())
                    .is_none_or(|field| field.doc_type_syntax.is_none())
            })
        {
            return Ok(initial);
        }
        let has_initial = initial.as_ref().is_some_and(|value| !value.typ.is_nil());
        let owner = SemanticId::member(self.identity.file_id, self.identity.value);
        // Keep the constructor field's contract when it supplies a value.
        // Otherwise, use the assignment that adds the field to this table.
        let member = self.model.require_complete(|| {
            let facts = self.model.file_facts();
            member_infos_with_key_mode(
                &self.model,
                &LuaType::TableConst(self.identity.clone()),
                key,
                MemberCollectMode::AllDefinitions,
            )
            .into_iter()
            .find(|info| {
                info.id
                    .as_ref()
                    .and_then(|id| facts?.member_by_id(id))
                    .is_some_and(|member| {
                        if has_initial {
                            member.owner == owner
                        } else {
                            member.owner != owner
                        }
                    })
            })
        })?;
        let typ = if has_initial {
            initial.map(|value| value.typ)
        } else {
            member
                .as_ref()
                .map(|info| info.typ.clone())
                .or_else(|| initial.map(|value| value.typ))
        };
        let Some(typ) = typ else {
            return Ok(None);
        };
        let typ = self
            .model
            .member_contract_type(member.as_ref().and_then(|info| info.id.as_ref()), typ);
        // Resolve nullable aliases before deciding whether __index supplies a value.
        let typ = self
            .model
            .require_complete(|| expand_alias_branches(&self.model, &typ))?
            .ok_or(TypeCheckFailReason::Unresolved)?;
        let typ = if check_presence
            && matches!(key, LuaMemberKey::Name(_))
            && let Some((table, range)) = &self.source
            && let Some(flow) = self
                .local_flow
                .get_or_init(|| LocalTableFlow::new(&self.model, table, *range))
        {
            self.model
                .require_complete(|| flow.refine_field_type(&self.model, key, typ, has_initial))?
        } else {
            typ
        };
        Ok(Some(ConstructorValue { typ, expr: None }))
    }

    pub(crate) fn member_value(
        &self,
        key: &LuaMemberKey,
    ) -> Result<Option<ConstructorValue<'_>>, TypeCheckFailReason> {
        let actual = self.own_member_value(key, true)?;
        if self.is_constructor
            || actual
                .as_ref()
                .is_some_and(|value| !value.typ.is_nullable())
        {
            return Ok(actual);
        }
        // __index supplies reads of absent fields; it does not add dictionary entries.
        let mut types = Vec::new();
        if let Some(value) = &actual {
            push_present_types(&mut types, &value.typ);
        }
        let mut identity = self.identity.clone();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(identity.clone()) {
                return Err(TypeCheckFailReason::Unresolved);
            }
            let model = self.model.model_for(identity.file_id);
            let index = model.require_complete(|| table_metatable_index_info(&model, &identity))?;
            match index.map(|info| info.typ) {
                Some(LuaType::TableConst(table)) => {
                    let prototype = Self::new(&self.model, &table, None)?;
                    let value = prototype.own_member_value(key, false)?;
                    if let Some(value) = value {
                        push_present_types(&mut types, &value.typ);
                        if !value.typ.is_nullable() {
                            break;
                        }
                    }
                    identity = table;
                }
                Some(LuaType::DocFunction(function)) => {
                    types.push(
                        function
                            .get_ret()
                            .get_result_slot_type(0)
                            .unwrap_or(LuaType::Nil),
                    );
                    break;
                }
                Some(index) => {
                    types.push(
                        model
                            .require_complete(|| model.member_type(&index, key))?
                            .unwrap_or(LuaType::Nil),
                    );
                    break;
                }
                None => {
                    if types.is_empty() {
                        return Ok(actual);
                    }
                    types.push(LuaType::Nil);
                    break;
                }
            }
        }
        Ok(Some(ConstructorValue {
            typ: LuaType::from_vec(types),
            expr: None,
        }))
    }

    pub(crate) fn field_entries(
        &self,
    ) -> impl Iterator<Item = Result<(LuaType, ConstructorValue<'_>), TypeCheckFailReason>> {
        let entries = self
            .constructor
            .field_entries()
            .flat_map(|entries| match entries {
                Ok(entries) => entries.into_iter().map(Ok).collect(),
                Err(err) => vec![Err(err)],
            });
        if self.is_constructor {
            return entries.collect::<Vec<_>>().into_iter();
        }
        let mut keys = HashSet::new();
        let mut values = Vec::new();
        for entry in entries {
            match entry {
                Ok((key, value)) => {
                    if let Some(member) = member_key(&key) {
                        keys.insert(member);
                    } else {
                        values.push(Ok((key, value)));
                    }
                }
                Err(err) => values.push(Err(err)),
            }
        }
        match self.model.require_complete(|| {
            member_infos_all(&self.model, &LuaType::TableConst(self.identity.clone()))
                .into_iter()
                .map(|info| info.key)
        }) {
            Ok(members) => keys.extend(members),
            Err(err) => values.push(Err(err)),
        }
        for key in keys {
            match self.own_member_value(&key, false) {
                Ok(Some(value)) if value.typ != LuaType::Nil => {
                    if let Some(key) = key.to_index_type() {
                        values.push(Ok((key, value)));
                    }
                }
                Ok(_) => {}
                Err(err) => values.push(Err(err)),
            }
        }
        values.into_iter()
    }
}

fn push_present_types(types: &mut Vec<LuaType>, typ: &LuaType) {
    match typ {
        LuaType::Union(union) => types.extend(union.iter().filter(|ty| !ty.is_nil()).cloned()),
        LuaType::Nil => {}
        typ => types.push(typ.clone()),
    }
}

/// Skip only grouping and containing constructors. Storing, indexing, returning
/// or aliasing the enclosing table all require its ordinary mutable contract.
fn enclosing_argument_value(mut node: LuaSyntaxNode) -> LuaSyntaxNode {
    while let Some(parent) = node.parent() {
        match parent.kind().into() {
            LuaSyntaxKind::ParenExpr
            | LuaSyntaxKind::TableFieldAssign
            | LuaSyntaxKind::TableFieldValue
            | LuaSyntaxKind::TableArrayExpr
            | LuaSyntaxKind::TableObjectExpr => node = parent,
            _ => break,
        }
    }
    node
}

fn table_is_argument_only(model: &SemanticModel, table: &LuaTableExpr) -> bool {
    let value = enclosing_argument_value(table.syntax().clone());
    // A different enclosing value means this record sits inside an outer expression.
    let nested = &value != table.syntax();
    let Some(parent) = value.parent() else {
        return false;
    };
    if parent.kind() == LuaSyntaxKind::CallArgList.into() {
        return true;
    }
    let Some(decl) = LuaLocalStat::cast(parent)
        .and_then(|local| local.get_local_name_by_value(LuaExpr::cast(value)?))
        .and_then(|name| model.file_facts()?.decl_at_offset(name.get_position()))
    else {
        return false;
    };
    if !nested {
        // Standalone mutable records retain the existing direct-argument rule.
        let Some(tree) = model.syntax_tree() else {
            return false;
        };
        let root = tree.get_red_root();
        let references = model.decl_references(&decl.id);
        return !references.is_empty()
            && references.iter().all(|syntax| {
                syntax
                    .to_node_from_root(&root)
                    .and_then(|node| enclosing_argument_value(node).parent())
                    .is_some_and(|parent| parent.kind() == LuaSyntaxKind::CallArgList.into())
            });
    }
    // All nested records share a declaration. Walk its references only once
    // per request. type_of_expr_cached marks queries InProgress before
    // inference, so re-entry via scalar_read cannot loop or publish an
    // answer based on an incomplete query.
    if let Some(stable) = model.cache.borrow().stable_records.get(&decl.id) {
        return *stable;
    }
    let revision = model.cache.borrow().revision();
    let stable = stable_record_use(model, &decl.id);
    model.cache.publish_if_complete(revision, |cache| {
        cache.stable_records.insert(decl.id.clone(), stable);
    });
    stable
}

enum ArgumentEffect {
    Ignored,
    Read,
    MayWrite,
    Parameter(Binding),
}

/// Follow all local bindings, including multiple returns and custom iterators.
/// Check same-file helper parameters and known mutators. As for direct arguments, a call
/// without a visible write is not proof that a row changed.
fn stable_record_use(model: &SemanticModel, id: &SemanticId) -> bool {
    let Some(tree) = model.syntax_tree() else {
        return false;
    };
    let root = tree.get_red_root();
    let mut pending: Vec<_> = model
        .decl_references(id)
        .into_iter()
        .map(|id| (id, None))
        .collect();
    if pending.is_empty() {
        return false;
    }
    let mut seen = HashSet::new();
    while let Some((syntax, helper)) = pending.pop() {
        let Some(node) = syntax.to_node_from_root(&root) else {
            return false;
        };
        // Parameter references join the same worklist as local aliases.
        // Each position is visited once, including recursive helper calls.
        let Some(bindings) = record_bindings(model, node, helper) else {
            return false;
        };
        for Binding { position, helper } in bindings {
            if !seen.insert((position, helper)) {
                continue;
            }
            let Some(decl) = model
                .file_facts()
                .and_then(|facts| facts.decl_at_offset(position))
            else {
                return false;
            };
            pending.extend(
                model
                    .decl_references(&decl.id)
                    .into_iter()
                    .map(|id| (id, helper)),
            );
        }
    }
    true
}

fn is_condition(parent: &LuaSyntaxNode) -> bool {
    matches!(
        parent.kind().into(),
        LuaSyntaxKind::IfStat
            | LuaSyntaxKind::ElseIfClauseStat
            | LuaSyntaxKind::WhileStat
            | LuaSyntaxKind::RepeatStat
    )
}

/// Only a complete answer can rule out aliases. Incomplete queries change
/// the cache revision, so the surrounding walk cannot publish their result.
fn scalar_read(model: &SemanticModel, node: &LuaSyntaxNode) -> bool {
    let Some(expr) = LuaExpr::cast(node.clone()) else {
        return false;
    };
    let scalar = |ty: &LuaType| ty.is_nil() || ty.is_string() || ty.is_boolean() || ty.is_number();
    model
        .require_complete(|| model.type_of_expr(expr.get_syntax_id()))
        .is_ok_and(|ty| match ty {
            LuaType::Union(union) => union.iter().all(scalar),
            LuaType::Variadic(values) => {
                matches!(values.as_ref(), VariadicType::Multi(slots) if slots.iter().all(scalar))
            }
            _ => scalar(&ty),
        })
}

struct Binding {
    position: TextSize,
    helper: Option<TextRange>,
}

/// Collect local and helper aliases while following the value to its consumer.
/// None means a possible write or escape, including incomplete syntax.
fn record_bindings(
    model: &SemanticModel,
    mut node: LuaSyntaxNode,
    helper_closure_range: Option<TextRange>,
) -> Option<Vec<Binding>> {
    let mut bindings = Vec::new();
    // Climb expressions that can forward the value. A read ends this path,
    // local aliases extend the worklist, and a write or escape rejects it.
    loop {
        node = enclosing_argument_value(node);
        let parent = node.parent()?;
        if let Some(index) = LuaIndexExpr::cast(parent.clone()) {
            // A scalar dispatch key is consumed. A prefix can expose the row.
            if index.get_prefix_expr()?.syntax() != &node {
                return scalar_read(model, &node).then_some(bindings);
            }
            if parent
                .parent()
                .and_then(LuaCallExpr::cast)
                .is_some_and(|call| call.is_colon_call())
                && scalar_read(model, &node)
            {
                return Some(bindings);
            }
            node = parent;
            continue;
        }
        if is_condition(&parent)
            || matches!(
                parent.kind().into(),
                LuaSyntaxKind::CallExprStat | LuaSyntaxKind::ForStat
            )
        {
            return Some(bindings);
        }
        match LuaExpr::cast(parent.clone()) {
            Some(LuaExpr::UnaryExpr(expr))
                if expr.get_op_token()?.get_op() == UnaryOperator::OpNot =>
            {
                return Some(bindings);
            }
            Some(LuaExpr::BinaryExpr(expr))
                if matches!(
                    expr.get_op_token()?.get_op(),
                    BinaryOperator::OpEq
                        | BinaryOperator::OpNe
                        | BinaryOperator::OpLt
                        | BinaryOperator::OpLe
                        | BinaryOperator::OpGt
                        | BinaryOperator::OpGe
                ) =>
            {
                return Some(bindings);
            }
            Some(LuaExpr::BinaryExpr(_) | LuaExpr::UnaryExpr(_)) => {
                node = parent;
                continue;
            }
            _ => {}
        }
        if parent.kind() == LuaSyntaxKind::CallArgList.into() {
            let call = LuaCallExpr::cast(parent.parent()?)?;
            let mut args = call.get_args_list()?.get_args();
            let slot = args.position(|arg| arg.syntax() == &node)?;
            // A final call can supply additional arguments, including one
            // after an unused parameter. Do not silently drop those slots.
            if let Some(inner) = LuaCallExpr::cast(node.clone())
                && args.next().is_none()
                && model
                    .require_complete(|| model.type_of_expr(inner.get_syntax_id()))
                    .ok()?
                    .contain_multi_return()
            {
                return scalar_read(model, &node).then_some(bindings);
            }
            match argument_effect(model, &call, slot)? {
                ArgumentEffect::Ignored => return Some(bindings),
                ArgumentEffect::MayWrite => return scalar_read(model, &node).then_some(bindings),
                ArgumentEffect::Parameter(binding) => bindings.push(binding),
                ArgumentEffect::Read => {}
            }
            node = call.syntax().clone();
            continue;
        }
        if let Some(local) = LuaLocalStat::cast(parent.clone()) {
            let mut values = local.get_value_exprs();
            let slot = values.position(|expr| expr.syntax() == &node)?;
            // Only a trailing call can supply more than one local.
            let multiple = LuaCallExpr::can_cast(node.kind().into()) && values.next().is_none();
            let names = local.get_local_name_list().skip(slot);
            bindings.extend(
                names
                    .take(if multiple { usize::MAX } else { 1 })
                    .map(|name| Binding {
                        position: name.get_position(),
                        helper: helper_closure_range,
                    }),
            );
            return Some(bindings);
        }
        if let Some(loop_stat) = LuaForRangeStat::cast(parent.clone()) {
            // Only the standard iterators have a known key slot. Custom
            // iterators may yield the row in any position.
            let builtin = LuaCallExpr::cast(node)?.get_prefix_expr()?;
            let skip_key = ["pairs", "ipairs"]
                .iter()
                .any(|name| model.resolves_to_builtin(builtin.clone(), name).is_some());
            bindings.extend(
                loop_stat
                    .get_var_name_list()
                    .skip(usize::from(skip_key))
                    .map(|name| Binding {
                        position: name.get_position(),
                        helper: helper_closure_range,
                    }),
            );
            return Some(bindings);
        }
        if let Some(stat) = LuaAssignStat::cast(parent.clone()) {
            let (targets, _) = stat.get_var_and_expr_list();
            if targets.iter().any(|target| target.syntax() == &node) {
                // Rebinding a local does not write through it.
                return matches!(LuaExpr::cast(node), Some(LuaExpr::NameExpr(_)))
                    .then_some(bindings);
            }
            return scalar_read(model, &node).then_some(bindings);
        }
        if parent.kind() == LuaSyntaxKind::ReturnStat.into() {
            // The caller follows all results from this helper. A nested
            // closure can still return a captured alias independently.
            if let Some(scope) = helper_closure_range
                && parent
                    .ancestors()
                    .find_map(LuaClosureExpr::cast)
                    .is_some_and(|closure| closure.get_range() == scope)
            {
                return Some(bindings);
            }
            return scalar_read(model, &node).then_some(bindings);
        }
        return None;
    }
}

/// Account for protected calls and aliases of mutating functions. Do not
/// trust a local initializer after reassignment. None means unresolved syntax.
fn argument_effect(
    model: &SemanticModel,
    call: &LuaCallExpr,
    mut slot: usize,
) -> Option<ArgumentEffect> {
    let mut callee = call.get_prefix_expr()?;
    // A colon call supplies its receiver before the explicit arguments.
    slot += usize::from(call.is_colon_call());
    for (name, offset) in [("pcall", 1), ("xpcall", 2)] {
        if model.resolves_to_builtin(callee.clone(), name).is_some() {
            callee = call.get_args_list()?.get_args().next()?;
            // Remap from the protected call to the callback's parameter.
            slot = slot.checked_sub(offset)?;
            break;
        }
    }
    let mut seen = HashSet::new();
    loop {
        if let LuaExpr::ParenExpr(paren) = callee {
            callee = paren.get_expr()?;
            continue;
        }
        if is_builtin_mutator(model, &callee) {
            return Some(ArgumentEffect::MayWrite);
        }
        let LuaExpr::NameExpr(name) = &callee else {
            break;
        };
        let Some(decl) = model
            .resolve_name(name.get_position())
            .or_else(|| model.global_decl(name.get_name_text()?.as_str()))
        else {
            return Some(ArgumentEffect::Read);
        };
        if model
            .flow_tree()
            .is_some_and(|tree| tree.has_decl_assignment(&decl))
        {
            return Some(ArgumentEffect::MayWrite);
        }
        if !seen.insert(decl.clone()) {
            return Some(ArgumentEffect::Read);
        }
        if let SemanticId::Decl(key) = &decl
            && key.file_id != model.file_id()
            && !model.is_std_file(key.file_id)
            && !model.db().is_library_file(key.file_id)
        {
            // A global in another file may ignore its argument even if
            // the result type is unknown. Never enqueue foreign offsets.
            let foreign = model.model_for(key.file_id);
            let ignored = closure_for_decl(&foreign, &decl)
                .and_then(|closure| parameter_effect(&foreign, &closure, slot))
                .is_some_and(|effect| matches!(effect, ArgumentEffect::Ignored));
            return Some(if ignored {
                ArgumentEffect::Ignored
            } else {
                ArgumentEffect::Read
            });
        }
        let Some(initializer) = model
            .file_facts()
            .and_then(|f| f.decl_by_id(&decl))
            .and_then(|d| d.value_expr_syntax)
            .and_then(|id| id.to_node_from_root(&model.syntax_tree()?.get_red_root()))
            .and_then(LuaExpr::cast)
        else {
            return Some(ArgumentEffect::Read);
        };
        callee = initializer;
    }
    // Resolve module functions in this file only. Offsets from another
    // file must never enter the caller's local reference worklist.
    if let LuaExpr::IndexExpr(index) = &callee
        && let Some(id) = model
            .resolve_member(index)
            .and_then(|member| member.member_id)
        && let Some(member) = model.file_facts()?.member_by_id(&id)
    {
        let facts = model.file_facts()?;
        if facts
            .members_of_owner(&member.owner)
            .any(|other| other.key == member.key && other.id != id)
        {
            return Some(ArgumentEffect::MayWrite);
        }
        if let Some(value) = member.value_syntax
            && let Some(closure) =
                LuaClosureExpr::cast(value.to_node_from_root(&model.syntax_tree()?.get_red_root())?)
        {
            // A method definition omits self from the written parameters.
            // A dot call (also pcall) may pass the tracked value as self.
            if member.is_method {
                let Some(explicit) = slot.checked_sub(1) else {
                    return Some(ArgumentEffect::MayWrite);
                };
                slot = explicit;
            }
            callee = LuaExpr::ClosureExpr(closure);
        }
    }
    if let LuaExpr::ClosureExpr(closure) = callee {
        return parameter_effect(model, &closure, slot);
    }
    Some(ArgumentEffect::Read)
}

fn closure_for_decl(model: &SemanticModel, decl: &SemanticId) -> Option<LuaClosureExpr> {
    let value = model.file_facts()?.decl_by_id(decl)?.value_expr_syntax?;
    LuaClosureExpr::cast(value.to_node_from_root(&model.syntax_tree()?.get_red_root())?)
}

fn parameter_effect(
    model: &SemanticModel,
    closure: &LuaClosureExpr,
    slot: usize,
) -> Option<ArgumentEffect> {
    for (i, param) in closure.get_params_list()?.get_params().enumerate() {
        if param.is_dots() {
            return Some(ArgumentEffect::MayWrite);
        }
        if i == slot {
            // Unused parameters cannot carry this argument into a result.
            let decl = model.file_facts()?.decl_at_offset(param.get_position())?;
            if model.decl_references(&decl.id).is_empty() {
                return Some(ArgumentEffect::Ignored);
            }
            return Some(ArgumentEffect::Parameter(Binding {
                position: param.get_position(),
                helper: Some(closure.get_range()),
            }));
        }
    }
    Some(ArgumentEffect::Read)
}

fn is_builtin_mutator(model: &SemanticModel, callee: &LuaExpr) -> bool {
    if model
        .resolves_to_builtin(callee.clone(), "rawset")
        .is_some()
    {
        return true;
    }
    let LuaExpr::IndexExpr(index) = callee else {
        return false;
    };
    index
        .get_index_key()
        .is_some_and(|key| matches!(key.get_path_part().as_str(), "insert" | "move"))
        && index
            .get_prefix_expr()
            .is_some_and(|table| model.resolves_to_builtin(table, "table").is_some())
}
