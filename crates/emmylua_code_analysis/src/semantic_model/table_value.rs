//! Constructor values and inferred field contracts for whole-table checks.

use std::cell::OnceCell;

use emmylua_parser::{
    BinaryOperator, LuaAssignStat, LuaAstNode, LuaAstToken, LuaCallExpr, LuaClosureExpr, LuaExpr,
    LuaForRangeStat, LuaIndexExpr, LuaLiteralToken, LuaLocalStat, LuaSyntaxId, LuaSyntaxKind,
    LuaSyntaxNode, LuaTableExpr, LuaTableField, UnaryOperator,
};
use hashbrown::HashSet;
use rowan::{TextRange, TextSize};

use super::SemanticModel;
use super::cache::CacheEntry;
use super::flow::LocalTableFlow;
use super::member::{
    MemberCollectMode, member_infos_all, member_infos_with_key_mode, table_metatable_index_info,
};
use super::table_constructor::{ConstructorValue, TableConstructor, member_key};
use super::type_check::TypeCheckFailReason;
use super::type_eval::expand_alias_branches;
use crate::semantic_db::def::{DeclKind, TypeDefKind};
use crate::{FileId, InFiled, LuaMemberKey, LuaType, SemanticId, VariadicType};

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
        let argument_only = !is_constructor && table_keeps_tags(&model, &table, expression);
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
            // An expression stored as a key can be recovered in the first
            // result of pairs or next. Only follow field values into a table.
            LuaSyntaxKind::TableFieldAssign => {
                if !LuaTableField::cast(parent.clone())
                    .and_then(|field| field.get_value_expr())
                    .is_some_and(|value| value.syntax() == &node)
                {
                    break;
                }
                node = parent;
            }
            LuaSyntaxKind::ParenExpr
            | LuaSyntaxKind::TableFieldValue
            | LuaSyntaxKind::TableArrayExpr
            | LuaSyntaxKind::TableObjectExpr => node = parent,
            _ => break,
        }
    }
    node
}

fn table_keeps_tags(
    model: &SemanticModel,
    table: &LuaTableExpr,
    expression: Option<&InFiled<TextRange>>,
) -> bool {
    let value = enclosing_argument_value(table.syntax().clone());
    // A nested record is a field value of an enclosing table constructor.
    let nested = table
        .syntax()
        .ancestors()
        .take_while(|node| node != &value)
        .any(|node| {
            matches!(
                node.kind().into(),
                LuaSyntaxKind::TableFieldAssign | LuaSyntaxKind::TableFieldValue
            )
        });
    let Some(parent) = value.parent() else {
        return false;
    };
    if parent.kind() == LuaSyntaxKind::CallArgList.into() {
        return true;
    }
    let Some(decl) = LuaLocalStat::cast(parent.clone())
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
    // Check only the argument at this call, never an alias returned by it.
    if expression.is_some_and(|arg| is_single_direct_use(model, &decl.id, &parent, arg)) {
        return true;
    }
    // Different expressions can ask about the same declaration during inference.
    // Mark the walk itself as active before querying any of those expressions.
    let revision = {
        let mut cache = model.cache.borrow_mut();
        if let Some(entry) = cache.stable_records.get(&decl.id) {
            return entry.get_complete(&cache).copied().unwrap_or(false);
        }
        cache
            .stable_records
            .insert(decl.id.clone(), CacheEntry::InProgress);
        cache.revision()
    };
    let stable = stable_record_use(model, &decl.id);
    let mut cache = model.cache.borrow_mut();
    if !cache.is_complete(revision) {
        cache.stable_records.remove(&decl.id);
        return false;
    }
    cache
        .stable_records
        .insert(decl.id.clone(), CacheEntry::Ready(stable));
    stable
}

/// One use may be in a conditional or assignment, but it must not run
/// repeatedly on the same record. Multiple calls need the full write check.
fn is_single_direct_use(
    model: &SemanticModel,
    id: &SemanticId,
    declaration: &LuaSyntaxNode,
    arg: &InFiled<TextRange>,
) -> bool {
    if arg.file_id != model.file_id() {
        return false;
    }
    let references = model.decl_references(id);
    let [reference] = references.as_slice() else {
        return false;
    };
    let Some(value) = model
        .syntax_tree()
        .and_then(|tree| reference.to_node(&tree))
        .map(enclosing_argument_value)
    else {
        return false;
    };
    if value.text_range() != arg.value
        || !value
            .parent()
            .is_some_and(|p| p.kind() == LuaSyntaxKind::CallArgList.into())
    {
        return false;
    }
    let Some(block) = declaration.parent() else {
        return false;
    };
    for node in value.ancestors() {
        if node == block {
            return true;
        }
        if matches!(
            node.kind().into(),
            LuaSyntaxKind::ForStat
                | LuaSyntaxKind::ForRangeStat
                | LuaSyntaxKind::RepeatStat
                | LuaSyntaxKind::WhileStat
                | LuaSyntaxKind::ClosureExpr
        ) {
            return false;
        }
        // A label between the declaration and use can allow a backwards goto.
        if node
            .parent()
            .is_some_and(|p| p.kind() == LuaSyntaxKind::Block.into())
            && std::iter::successors(node.prev_sibling(), |n| n.prev_sibling())
                .take_while(|prev| prev != declaration)
                .any(|prev| prev.kind() == LuaSyntaxKind::LabelStat.into())
        {
            return false;
        }
    }
    false
}

enum ArgumentEffect {
    /// No write is visible and the result cannot alias the argument.
    NoAlias,
    /// No write is visible. Continue following possible aliases in the result.
    Read,
    /// A mutator or ambiguous binding invalidates a table tag. A proven
    /// scalar is passed by value and cannot expose the original row.
    MayWrite,
    /// Visit the parameter in its own file as well as following the result.
    Parameter(Binding),
    /// Library callbacks may receive the tracked table or an element.
    /// Even an empty list follows the call result for possible aliases.
    Callback(Vec<Binding>),
}

/// Follow all local bindings, including multiple returns and custom iterators.
/// Keep the declaring file with each helper parameter. Syntax offsets alone
/// cannot distinguish a helper in a different project file.
fn stable_record_use(model: &SemanticModel, id: &SemanticId) -> bool {
    let mut pending = vec![(id.clone(), None)];
    let mut seen = HashSet::new();
    while let Some((decl, helper)) = pending.pop() {
        if !seen.insert((decl.clone(), helper)) {
            continue;
        }
        let SemanticId::Decl(key) = &decl else {
            return false;
        };
        let context = model.model_for(key.file_id);
        let Some(tree) = context.syntax_tree() else {
            return false;
        };
        let root = tree.get_red_root();
        let references = context.decl_references(&decl);
        if references.is_empty() && &decl == id {
            return false;
        }
        for syntax in references {
            let Some(node) = syntax.to_node_from_root(&root) else {
                return false;
            };
            let Some(bindings) = record_bindings(&context, node, helper) else {
                return false;
            };
            for binding in bindings {
                let Some(alias) = model
                    .file_facts_of(binding.file)
                    .and_then(|facts| facts.decl_at_offset(binding.position))
                else {
                    return false;
                };
                pending.push((alias.id.clone(), binding.helper));
            }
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
        .require_complete(|| {
            expand_alias_branches(model, &model.type_of_expr(expr.get_syntax_id()))
        })
        .ok()
        .flatten()
        .is_some_and(|ty| match ty {
            LuaType::Union(union) => union.iter().all(scalar),
            LuaType::Variadic(values) => {
                matches!(values.as_ref(), VariadicType::Multi(slots) if slots.iter().all(scalar))
            }
            _ => scalar(&ty),
        })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Helper {
    closure: LuaSyntaxId,
    // Resolve callback parameters to the actual arguments of this direct call.
    caller: Option<LuaSyntaxId>,
}

struct Binding {
    file: FileId,
    position: TextSize,
    /// Returns of this closure are already followed at the call site.
    helper: Option<Helper>,
}

/// Collect local and helper aliases while following the value to its consumer.
/// None rejects the path (possible write, escape or incomplete syntax).
/// An empty vector means a safe read with no aliases left to visit.
fn record_bindings(
    model: &SemanticModel,
    mut node: LuaSyntaxNode,
    helper: Option<Helper>,
) -> Option<Vec<Binding>> {
    let mut bindings = Vec::new();
    // Climb expressions that can forward the value. A read ends this path,
    // local aliases extend the worklist, and a write or escape rejects it.
    loop {
        // Copying a scalar into a constructor cannot expose the original
        // row, even when the new table is passed to an opaque function.
        if matches!(
            node.parent()?.kind().into(),
            LuaSyntaxKind::TableFieldAssign | LuaSyntaxKind::TableFieldValue
        ) && scalar_read(model, &node)
        {
            return Some(bindings);
        }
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
            match argument_effect(model, &call, &node, helper)? {
                ArgumentEffect::NoAlias => return Some(bindings),
                // A callee can mutate a table, but receives a scalar by value.
                ArgumentEffect::MayWrite => return scalar_read(model, &node).then_some(bindings),
                ArgumentEffect::Parameter(binding) => bindings.push(binding),
                ArgumentEffect::Callback(parameters) => bindings.extend(parameters),
                ArgumentEffect::Read => {}
            }
            node = call.syntax().clone();
            continue;
        }
        return finish_record_use(model, node, parent, helper, bindings);
    }
}

/// Once the expression is complete, collect its local targets or reject
/// a write or escape. The caller follows any returned bindings.
fn finish_record_use(
    model: &SemanticModel,
    node: LuaSyntaxNode,
    parent: LuaSyntaxNode,
    helper: Option<Helper>,
    mut bindings: Vec<Binding>,
) -> Option<Vec<Binding>> {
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
                    file: model.file_id(),
                    position: name.get_position(),
                    helper,
                }),
        );
        return Some(bindings);
    }
    if let Some(loop_stat) = LuaForRangeStat::cast(parent.clone()) {
        bindings.extend(
            loop_stat
                .get_var_name_list()
                .skip(first_value_slot(model, &loop_stat, node)?)
                .map(|name| Binding {
                    file: model.file_id(),
                    position: name.get_position(),
                    helper,
                }),
        );
        return Some(bindings);
    }
    if let Some(stat) = LuaAssignStat::cast(parent.clone()) {
        let (targets, _) = stat.get_var_and_expr_list();
        if targets.iter().any(|target| target.syntax() == &node) {
            // Rebinding a local does not write through it.
            return matches!(LuaExpr::cast(node), Some(LuaExpr::NameExpr(_))).then_some(bindings);
        }
        return scalar_read(model, &node).then_some(bindings);
    }
    if parent.kind() == LuaSyntaxKind::ReturnStat.into() {
        return (returns_to_caller(&parent, helper) || scalar_read(model, &node))
            .then_some(bindings);
    }
    None
}

fn first_value_slot(
    model: &SemanticModel,
    loop_stat: &LuaForRangeStat,
    node: LuaSyntaxNode,
) -> Option<usize> {
    // In "next, rows" the table is the iterator state, not a call result.
    let mut expressions = loop_stat.get_expr_list();
    let iterator = expressions.next()?;
    if expressions
        .next()
        .is_some_and(|state| state.syntax() == &node)
        && model.resolves_to_builtin(iterator, "next").is_some()
    {
        return Some(1);
    }
    // Only the standard iterators have a known key slot. Custom
    // iterators may yield the row in any position.
    // Without an iterator call we cannot identify its result slots.
    let builtin = LuaCallExpr::cast(node)?.get_prefix_expr()?;
    let skip_key = ["pairs", "ipairs"]
        .iter()
        .any(|name| model.resolves_to_builtin(builtin.clone(), name).is_some());
    Some(usize::from(skip_key))
}

// The caller follows results from this helper. A nested closure may
// independently expose a captured alias.
fn returns_to_caller(parent: &LuaSyntaxNode, helper: Option<Helper>) -> bool {
    helper.is_some_and(|scope| {
        parent
            .ancestors()
            .find_map(LuaClosureExpr::cast)
            .is_some_and(|closure| closure.get_syntax_id() == scope.closure)
    })
}

/// Number of arguments before the protected function's own arguments.
fn protected_call_offset(model: &SemanticModel, callee: &LuaExpr) -> Option<usize> {
    [("pcall", 1), ("xpcall", 2)]
        .into_iter()
        .find_map(|(name, offset)| {
            model
                .resolves_to_builtin(callee.clone(), name)
                .map(|_| offset)
        })
}

/// Account for protected calls and aliases of mutating functions. Do not
/// trust a local initializer after reassignment. Unknown callees may mutate
/// tables (`MayWrite`), but a proven scalar cannot alias a row. Return `None`
/// for missing syntax, ambiguous slots or incomplete inference, which reject
/// the path even for a scalar.
fn argument_effect(
    model: &SemanticModel,
    call: &LuaCallExpr,
    node: &LuaSyntaxNode,
    helper: Option<Helper>,
) -> Option<ArgumentEffect> {
    let mut args = call.get_args_list()?.get_args();
    let mut slot = args.position(|arg| arg.syntax() == node)?;
    // A final call can supply additional arguments, including one
    // after an unused parameter. Do not silently drop those slots.
    if let Some(inner) = LuaCallExpr::cast(node.clone())
        && args.next().is_none()
        && model
            .require_complete(|| model.type_of_expr(inner.get_syntax_id()))
            .ok()?
            .contain_multi_return()
    {
        return Some(ArgumentEffect::MayWrite);
    }
    let mut callee = call.get_prefix_expr()?;
    // slot is relative to the current callee, including an implicit receiver.
    // callee_arg_base indexes its first explicit argument in the original call.
    slot += usize::from(call.is_colon_call());
    let mut can_map_callback_args = !call.is_colon_call();
    let mut callee_arg_base = 0;
    let mut seen = HashSet::new();
    loop {
        if let LuaExpr::ParenExpr(paren) = callee {
            callee = paren.get_expr()?;
            continue;
        }
        // Each layer consumes the callback and, for xpcall, an error handler.
        // In xpcall(pcall, print, reset, x), x moves from slot 3 to 1
        // after xpcall and then to slot 0 of reset after pcall.
        if let Some(offset) = protected_call_offset(model, &callee) {
            callee = call.get_args_list()?.get_args().nth(callee_arg_base)?;
            slot = slot.checked_sub(offset)?;
            callee_arg_base += offset;
            continue;
        }
        // A builtin miss falls through to project definitions.
        if let Some(effect) = builtin_effect(model, &callee, call, callee_arg_base) {
            return Some(effect);
        }
        if let LuaExpr::ClosureExpr(closure) = &callee {
            return parameter_effect(
                model,
                closure,
                slot,
                (can_map_callback_args && callee_arg_base == 0).then(|| call.get_syntax_id()),
            );
        }
        let Some(id) = resolve_expr_id(model, &callee) else {
            return Some(ArgumentEffect::MayWrite);
        };
        // Repeated protected-call aliases can be valid at different depths.
        if !seen.insert((id.clone(), callee_arg_base)) {
            return Some(ArgumentEffect::MayWrite);
        }
        let Some((value, method)) = unique_definition(model, &id, helper) else {
            return Some(ArgumentEffect::MayWrite);
        };
        // A method definition omits self from the written parameters.
        // In a dot call such as registry.method(rows), rows binds to self.
        if method {
            can_map_callback_args = false;
            let Some(explicit) = slot.checked_sub(1) else {
                return Some(ArgumentEffect::MayWrite);
            };
            slot = explicit;
        }
        callee = value.value;
        let file = value.file_id;
        let context = model.model_for(file);
        if model.db().is_library_file(file) {
            // Protected calls and methods can shift the tracked argument.
            if callee_arg_base != 0 || method || call.is_colon_call() {
                return Some(ArgumentEffect::MayWrite);
            }
            let effect = library_argument_effect(model, call, node, slot, &context, &callee);
            return Some(effect.unwrap_or(ArgumentEffect::MayWrite));
        }
        if file != model.file_id() {
            // Only a direct definition can be followed outside this file.
            // Never resolve foreign alias expressions in the caller's scope.
            return match callee {
                LuaExpr::ClosureExpr(closure) => parameter_effect(&context, &closure, slot, None),
                _ => Some(ArgumentEffect::MayWrite),
            };
        }
    }
}

/// Accept a named literal record as the final argument. If preceded by
/// other arguments, require a project handler and allow only handlers,
/// scalar values and library enum keys. None rejects an unknown shape.
fn library_argument_effect(
    model: &SemanticModel,
    call: &LuaCallExpr,
    node: &LuaSyntaxNode,
    slot: usize,
    context: &SemanticModel,
    callee: &LuaExpr,
) -> Option<ArgumentEffect> {
    let args = call.get_args_list()?;
    if node.kind() != LuaSyntaxKind::NameExpr.into() || slot + 1 != args.get_args().count() {
        return None;
    }
    let record = literal_record_argument(model, node)?;
    let effect = library_stub_effect(context, callee);
    if slot == 0 {
        return Some(effect);
    }
    // A handler may expose the record despite a declared scalar return.
    match effect {
        ArgumentEffect::NoAlias | ArgumentEffect::Read => {
            let handlers = library_callback_bindings(model, args.get_args().take(slot), &record)?;
            Some(ArgumentEffect::Callback(handlers))
        }
        // Never discard an existing write or an unexpected stub binding.
        ArgumentEffect::MayWrite | ArgumentEffect::Parameter(_) | ArgumentEffect::Callback(_) => {
            Some(ArgumentEffect::MayWrite)
        }
    }
}

/// None rejects an unrecognized registration. A successful list contains
/// the handler parameters to follow as possible aliases and can be empty.
fn library_callback_bindings(
    model: &SemanticModel,
    preceding: impl Iterator<Item = LuaExpr>,
    record: &LuaTableExpr,
) -> Option<Vec<Binding>> {
    let mut bindings = Vec::new();
    let mut has_callback = false;
    let keys = record_field_names(record)?;
    for arg in preceding {
        if scalar_read(model, arg.syntax()) {
            continue;
        }
        let value = resolve_registration_argument(model, arg)?;
        let file = value.file_id;
        if model.db().is_library_file(file) {
            if !is_library_key_table(model, file, &value.value) {
                return None;
            }
            continue;
        }
        let LuaExpr::ClosureExpr(callback) = value.value else {
            return None;
        };
        has_callback = true;
        collect_handler_parameters(&model.model_for(file), &callback, &keys, &mut bindings)?;
    }
    // Without a handler this could be a setter taking a key and a mutable table.
    has_callback.then_some(bindings)
}

/// Queue parameters that could expose the record. A variadic handler has
/// no fixed binding for its extra arguments, so reject the registration.
fn collect_handler_parameters(
    model: &SemanticModel,
    callback: &LuaClosureExpr,
    keys: &HashSet<String>,
    bindings: &mut Vec<Binding>,
) -> Option<()> {
    for param in callback.get_params_list()?.get_params() {
        if param.is_dots() {
            return None;
        }
        let decl = model.file_facts()?.decl_at_offset(param.get_position())?;
        if !only_reads_independent_values(model, &decl.id, keys) {
            bindings.push(Binding {
                file: model.file_id(),
                position: param.get_position(),
                helper: None,
            });
        }
    }
    Some(())
}

/// Accept only class-annotated empty keys in a library enum. A class
/// annotation by itself could also mark a mutable store.
fn is_library_key_table(model: &SemanticModel, file: FileId, expr: &LuaExpr) -> bool {
    let LuaExpr::TableExpr(table) = expr else {
        return false;
    };
    let Some(field) = table.get_parent::<LuaTableField>() else {
        return false;
    };
    let Some(container) = field.get_parent::<LuaTableExpr>() else {
        return false;
    };
    let Some(owner) = container.syntax().parent() else {
        return false;
    };
    let Some(facts) = model.file_facts_of(file) else {
        return false;
    };
    table.get_fields().next().is_none()
        && facts
            .type_def_by_owner_syntax(field.get_syntax_id())
            .is_some_and(|def| def.kind == TypeDefKind::Class)
        && facts
            .type_def_by_owner_syntax(LuaSyntaxId::from_node(&owner))
            .is_some_and(|def| def.kind == TypeDefKind::Enum)
}

/// Collect field names at every depth because a callback can receive a row.
/// The outer alias walk rejects fields added after initialization.
fn record_field_names(record: &LuaTableExpr) -> Option<HashSet<String>> {
    // A computed field could match any access, so bail out on an unknown key.
    record
        .syntax()
        .descendants()
        .filter_map(LuaTableField::cast)
        .filter(LuaTableField::is_assign_field)
        .map(|field| {
            field
                .get_field_key()
                .filter(|key| !key.is_expr())
                .map(|key| key.get_path_part())
        })
        .collect()
}

fn resolve_registration_argument(model: &SemanticModel, arg: LuaExpr) -> Option<InFiled<LuaExpr>> {
    if matches!(arg, LuaExpr::ClosureExpr(_)) {
        return Some(InFiled::new(model.file_id(), arg));
    }
    let id = resolve_expr_id(model, &arg)?;
    // Resolve the initializer for both functions and empty library key tables.
    let (value, is_method) = unique_definition(model, &id, None)?;
    (!is_method).then_some(value)
}

/// Skip unused parameters and simple reads of scalars or native handles.
/// Follow every other use, including plain Lua classes that can wrap rows.
fn only_reads_independent_values(
    model: &SemanticModel,
    id: &SemanticId,
    keys: &HashSet<String>,
) -> bool {
    let Some(tree) = model.syntax_tree() else {
        return false;
    };
    let root = tree.get_red_root();
    model.decl_references(id).iter().all(|reference| {
        let Some(index) = reference
            .to_node_from_root(&root)
            .and_then(|node| node.parent())
            .and_then(LuaIndexExpr::cast)
        else {
            return false;
        };
        // A dynamic key could name any field of the record.
        let Some(key) = index.get_index_key().filter(|k| k.is_name()) else {
            return false;
        };
        let name = key.get_path_part();
        // A field present on the literal could expose a nested row.
        if keys.contains(&name) {
            return false;
        }
        // Chains, writes and call arguments need the full alias walk.
        if !is_assignment_source(&index) {
            return false;
        }
        independent_field(model, id, &name)
    })
}

/// Check each field on the declared parameter. Flow inference can discard
/// the right operand of an `or` expression when its left side is truthy.
fn independent_field(model: &SemanticModel, id: &SemanticId, name: &str) -> bool {
    model
        .require_complete(|| {
            let Some(owner) = model.type_of_decl(id) else {
                return false;
            };
            let fields = member_infos_with_key_mode(
                model,
                &owner,
                &LuaMemberKey::Name(name.into()),
                MemberCollectMode::AllDefinitions,
            );
            let independent = |ty: &LuaType| {
                ty.is_nil()
                    || ty.is_number()
                    || ty.is_string()
                    || ty.is_boolean()
                    || is_library_handle(model, ty)
            };
            !fields.is_empty()
                && fields.iter().all(|field| match &field.typ {
                    LuaType::Union(union) => union.iter().all(independent),
                    ty => independent(ty),
                })
        })
        .unwrap_or(false)
}

/// Accept a direct assignment source or a fallback like local x = event.a or event.b.
/// Chained writes and longer fallback expressions keep the full alias walk.
fn is_assignment_source(index: &LuaIndexExpr) -> bool {
    let value = match index.syntax().parent().and_then(LuaExpr::cast) {
        Some(LuaExpr::BinaryExpr(expr))
            if expr
                .get_op_token()
                .is_some_and(|op| op.get_op() == BinaryOperator::OpOr) =>
        {
            expr.syntax().clone()
        }
        _ => index.syntax().clone(),
    };
    let Some(parent) = value.parent() else {
        return false;
    };
    parent.kind() == LuaSyntaxKind::LocalStat.into()
        || LuaAssignStat::cast(parent).is_some_and(|assign| {
            let (_, values) = assign.get_var_and_expr_list();
            values.iter().any(|expr| expr.syntax() == &value)
        })
}

/// Trust a native library handle to be independent of the registration
/// table. Hidden references retained by native code are outside this walk.
/// Require a single, unambiguous chain of library classes down to userdata.
fn is_library_handle(model: &SemanticModel, ty: &LuaType) -> bool {
    let LuaType::Ref(mut id) = ty.clone() else {
        return false;
    };
    let mut seen = HashSet::new();
    while seen.insert(id.clone()) {
        let defs = model.type_defs_of(&id);
        let [def] = defs.as_slice() else {
            return false;
        };
        // base_types drops unknown parents. Check the source arity too.
        if !model.db().is_library_file(def.file_id) || def.base_types.len() != 1 {
            return false;
        }
        match model.base_types(&id).as_slice() {
            [LuaType::Userdata] => return true,
            [LuaType::Ref(base)] => id = base.clone(),
            _ => return false,
        }
    }
    false
}

/// Return the literal initializer of a named record. Reject forwarded
/// parameters, variables, calls and binary expressions (even 1 + 2).
/// The walk visits unary operands, so -1 passes but -f() fails.
fn literal_record_argument(model: &SemanticModel, node: &LuaSyntaxNode) -> Option<LuaTableExpr> {
    let table = model
        .resolve_name(node.text_range().start())
        .and_then(|id| model.file_facts()?.decl_by_id(&id)?.value_expr_syntax)
        .and_then(|syntax| syntax.to_node(model.syntax_tree()?))
        .and_then(LuaTableExpr::cast)?;
    table
        .syntax()
        .descendants()
        .filter_map(LuaExpr::cast)
        .all(|expr| match expr {
            LuaExpr::TableExpr(_) | LuaExpr::ParenExpr(_) | LuaExpr::UnaryExpr(_) => true,
            LuaExpr::LiteralExpr(literal) => matches!(
                literal.get_literal(),
                Some(
                    LuaLiteralToken::String(_)
                        | LuaLiteralToken::Number(_)
                        | LuaLiteralToken::Bool(_)
                        | LuaLiteralToken::Nil(_)
                )
            ),
            _ => false,
        })
        .then_some(table)
}

/// For a named argument, preserve tags across empty declarations
/// to avoid false positives on repeated calls. This can miss mutations in
/// hidden implementations. Any visible body is a possible writer.
fn library_stub_effect(context: &SemanticModel, callee: &LuaExpr) -> ArgumentEffect {
    let LuaExpr::ClosureExpr(closure) = callee else {
        return ArgumentEffect::MayWrite;
    };
    if closure
        .get_block()
        .is_some_and(|b| b.get_stats().next().is_some())
    {
        return ArgumentEffect::MayWrite;
    }
    // Read follows a possible result alias. Only a single declared scalar
    // proves NoAlias. Inferring the result can recurse into this argument.
    if returns_single_scalar(context, closure.get_syntax_id()) {
        ArgumentEffect::NoAlias
    } else {
        ArgumentEffect::Read
    }
}

fn returns_single_scalar(context: &SemanticModel, syntax: LuaSyntaxId) -> bool {
    let Some(docs) = context
        .file_facts()
        .and_then(|facts| facts.signature_by_closure(syntax))
        .and_then(|signature| signature.docs.as_ref())
    else {
        return false;
    };
    if docs.returns.len() != 1 || !docs.overloads.is_empty() || !docs.return_overloads.is_empty() {
        return false;
    }
    let Ok(Some(ty)) = context.require_complete(|| context.return_type(syntax)) else {
        // Incomplete inference leaves the result as a possible alias.
        return false;
    };
    ty.is_nil() || ty.is_string() || ty.is_boolean() || ty.is_number()
}

/// Resolve a named callee, registration argument or library receiver.
/// An unknown target must be treated as a possible writer.
/// Incomplete receiver inference also invalidates the surrounding cache revision.
fn resolve_expr_id(model: &SemanticModel, callee: &LuaExpr) -> Option<SemanticId> {
    match callee {
        LuaExpr::NameExpr(name) => model
            .resolve_name(name.get_position())
            .or_else(|| model.global_decl(name.get_name_text()?.as_str())),
        LuaExpr::IndexExpr(index) => {
            // A base-typed receiver can dispatch to an overriding writer.
            // Only a concrete table or the class definition itself proves
            // which implementation a member lookup will call.
            let receiver = index.get_prefix_expr()?;
            let ty = model
                .require_complete(|| model.type_of_expr(receiver.get_syntax_id()))
                .ok()?;
            match ty {
                LuaType::TableConst(_) | LuaType::Def(_) => model.resolve_member(index)?.member_id,
                LuaType::Ref(_) => {
                    let member = model.resolve_member(index)?.member_id?;
                    direct_library_member(model, &receiver, member)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Only trust a class-annotated receiver if the resolved member is a
/// direct field of the same library global's table constructor.
fn direct_library_member(
    model: &SemanticModel,
    receiver: &LuaExpr,
    member: SemanticId,
) -> Option<SemanticId> {
    let SemanticId::Member(key) = &member else {
        return None;
    };
    if !model.db().is_library_file(key.file_id) || !matches!(receiver, LuaExpr::NameExpr(_)) {
        return None;
    }
    let global = resolve_expr_id(model, receiver)?;
    let facts = model.file_facts_of(key.file_id)?;
    if !matches!(facts.decl_by_id(&global)?.kind, DeclKind::Global) {
        return None;
    }
    // Reuse the unique-definition checks to find the table initializer.
    let (value, _) = unique_definition(model, &global, None)?;
    if value.file_id != key.file_id {
        return None;
    }
    let LuaExpr::TableExpr(table) = value.value else {
        return None;
    };
    let direct = table
        .get_fields()
        .filter(LuaTableField::is_assign_field)
        .any(|field| {
            field.get_field_key().and_then(|name| name.get_range()) == Some(key.key_range)
        });
    direct.then_some(member)
}

/// Resolve a unique project definition or an external library declaration.
/// Reject ambiguous or reassigned names, standard definitions, project
/// @meta stubs and same-file library declarations. Callers must handle
/// external library results before inspecting a function as a local body.
fn unique_definition(
    model: &SemanticModel,
    id: &SemanticId,
    helper: Option<Helper>,
) -> Option<(InFiled<LuaExpr>, bool)> {
    let file = match id {
        SemanticId::Decl(key) => key.file_id,
        SemanticId::Member(key) => key.file_id,
        _ => return None,
    };
    // builtin_effect handles standard calls. Following a same-file library
    // stub as a local function would mistake its empty body for a no-op.
    let is_library = model.db().is_library_file(file);
    let same_file_library = is_library && file == model.file_id();
    if model.is_std_file(file) || same_file_library {
        return None;
    }
    let context = model.model_for(file);
    let facts = context.file_facts()?;
    // Project @meta stubs stay opaque. The caller handles external stubs.
    if facts.is_meta && !is_library {
        return None;
    }
    let (syntax, method) = if let Some(decl) = facts.decl_by_id(id) {
        if matches!(decl.kind, DeclKind::Global) {
            // The global definition itself counts as an assignment.
            if context.global_decls_named_primary(&decl.name).len() > 1 {
                return None;
            }
        } else if context.flow_tree()?.has_decl_assignment(id) {
            return None;
        }
        if matches!(decl.kind, DeclKind::Param) {
            let actual = callback_argument(model, helper?, id)?;
            return Some((InFiled::new(model.file_id(), actual), false));
        }
        (decl.value_expr_syntax?, false)
    } else {
        let member = facts.member_by_id(id)?;
        // The canonical lookup sees other files. The original file can
        // also contain a replacement hidden by canonicalization.
        if context
            .members_of_owner_key(&member.owner, &member.key)
            .iter()
            .any(|other| &other.id != id)
            || facts
                .members_of_owner(&member.owner)
                .any(|other| other.key == member.key && &other.id != id)
        {
            return None;
        }
        (member.value_syntax?, member.is_method)
    };
    let node = syntax.to_node_from_root(&context.syntax_tree()?.get_red_root())?;
    Some((InFiled::new(file, LuaExpr::cast(node)?), method))
}

/// Follow both rows passed to a named or inline table.sort comparator.
fn comparator_effect(model: &SemanticModel, closure: &LuaClosureExpr) -> ArgumentEffect {
    let Some(params) = closure.get_params_list() else {
        return ArgumentEffect::MayWrite;
    };
    let mut parameters = Vec::new();
    for param in params.get_params().take(2) {
        if param.is_dots() {
            return ArgumentEffect::MayWrite;
        }
        parameters.push(Binding {
            file: model.file_id(),
            position: param.get_position(),
            helper: Some(Helper {
                closure: closure.get_syntax_id(),
                caller: None,
            }),
        });
    }
    if parameters.is_empty() {
        ArgumentEffect::Read
    } else {
        ArgumentEffect::Callback(parameters)
    }
}

/// Resolve a callback formal in this particular helper invocation. The
/// declaration ID prevents a shadowing parameter from borrowing another call.
fn callback_argument(model: &SemanticModel, helper: Helper, id: &SemanticId) -> Option<LuaExpr> {
    let root = model.syntax_tree()?.get_red_root();
    let caller = LuaCallExpr::cast(helper.caller?.to_node_from_root(&root)?)?;
    let closure = LuaClosureExpr::cast(helper.closure.to_node_from_root(&root)?)?;
    let slot = closure
        .get_params_list()?
        .get_params()
        .position(|param| model.decl_by_offset(param.get_position()).as_ref() == Some(id))?;
    let actual = caller.get_args_list()?.get_args().nth(slot)?;
    match actual {
        LuaExpr::ClosureExpr(_) | LuaExpr::NameExpr(_) | LuaExpr::IndexExpr(_) => Some(actual),
        _ => None,
    }
}

fn parameter_effect(
    model: &SemanticModel,
    closure: &LuaClosureExpr,
    slot: usize,
    caller: Option<LuaSyntaxId>,
) -> Option<ArgumentEffect> {
    for (i, param) in closure.get_params_list()?.get_params().enumerate() {
        if param.is_dots() {
            return Some(ArgumentEffect::MayWrite);
        }
        if i == slot {
            // Unused parameters cannot carry this argument into a result.
            let decl = model.file_facts()?.decl_at_offset(param.get_position())?;
            if model.decl_references(&decl.id).is_empty() {
                return Some(ArgumentEffect::NoAlias);
            }
            return Some(ArgumentEffect::Parameter(Binding {
                file: model.file_id(),
                position: param.get_position(),
                helper: Some(Helper {
                    closure: closure.get_syntax_id(),
                    caller,
                }),
            }));
        }
    }
    // A non-vararg function discards surplus arguments.
    Some(ArgumentEffect::NoAlias)
}

/// None means this is not a recognized builtin. Continue resolving its
/// implementation, rejecting the use if that also fails.
fn builtin_effect(
    model: &SemanticModel,
    callee: &LuaExpr,
    call: &LuaCallExpr,
    start: usize,
) -> Option<ArgumentEffect> {
    if model
        .resolves_to_builtin(callee.clone(), "rawset")
        .is_some()
    {
        return Some(ArgumentEffect::MayWrite);
    }
    if [
        "assert", "type", "print", "tostring", "next", "pairs", "ipairs", "rawget", "select",
        "rawequal", "rawlen", "unpack",
    ]
    .iter()
    .any(|name| model.resolves_to_builtin(callee.clone(), name).is_some())
    {
        return Some(ArgumentEffect::Read);
    }
    let LuaExpr::IndexExpr(index) = callee else {
        return None;
    };
    model.resolves_to_builtin(index.get_prefix_expr()?, "table")?;
    match index.get_index_key()?.get_path_part().as_str() {
        "insert" | "move" => Some(ArgumentEffect::MayWrite),
        // No tag is rewritten. Follow possible aliases from remove and unpack.
        "remove" | "unpack" | "concat" => Some(ArgumentEffect::Read),
        "sort" => {
            // Reordering does not change a row tag, but a comparator can.
            let callback = call.get_args_list()?.get_args().nth(start + 1);
            match callback {
                Some(LuaExpr::ClosureExpr(closure)) => Some(comparator_effect(model, &closure)),
                Some(LuaExpr::NameExpr(name)) => {
                    let comparator = model
                        .resolve_name(name.get_position())
                        .and_then(|id| unique_definition(model, &id, None));
                    match comparator {
                        Some((value, false)) if value.file_id == model.file_id() => {
                            match value.value {
                                LuaExpr::ClosureExpr(closure) => {
                                    Some(comparator_effect(model, &closure))
                                }
                                _ => Some(ArgumentEffect::MayWrite),
                            }
                        }
                        _ => Some(ArgumentEffect::MayWrite),
                    }
                }
                Some(_) => Some(ArgumentEffect::MayWrite),
                None => Some(ArgumentEffect::Read),
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{LuaType, direct_library_member, stable_record_use};
    use emmylua_parser::{LuaAstNode, LuaCallExpr, LuaExpr};

    #[test]
    fn annotated_library_table_owns_only_its_direct_fields() {
        let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
        ws.analysis
            .add_library_workspace(&crate::WorkspaceFolder::new(
                ws.virtual_url_generator.new_path("vendor"),
                true,
            ));
        let source = r#"
            ---@meta
            ---@class Registry
            registry = {
                register = function(key, handler, rows) end,
                nested = { other = function() end },
            }
            function registry.outside() end
        "#;
        let lib = ws.def_file("vendor/registry.lua", source);
        let file = ws.def("registry.register()");
        let model = ws.analysis.semantic_model(file);
        let root = model.syntax_tree().unwrap().get_red_root();
        let call = root.descendants().find_map(LuaCallExpr::cast).unwrap();
        let LuaExpr::IndexExpr(index) = call.get_prefix_expr().unwrap() else {
            panic!()
        };
        let receiver = index.get_prefix_expr().unwrap();
        assert!(matches!(
            model.type_of_expr(receiver.get_syntax_id()),
            LuaType::Ref(_)
        ));
        // Test the receiver check independently of cross-file member selection.
        let facts = model.file_facts_of(lib).unwrap();
        let direct = |key: &str| {
            let position = source.find(key).unwrap() as u32;
            let member = facts.member_at_offset(position.into()).unwrap();
            direct_library_member(&model, &receiver, member.id.clone()).is_some()
        };
        assert!(direct("register ="));
        assert!(!direct("other ="));
        assert!(!direct("outside"));
    }

    #[test]
    fn stored_record_arguments_keep_same_file_library_calls_opaque() {
        // Library files skip diagnostics. Check the use walk directly.
        let mut ws = crate::VirtualWorkspace::new_with_init_std_lib();
        ws.analysis
            .add_library_workspace(&crate::WorkspaceFolder::new(
                ws.virtual_url_generator.new_path("vendor"),
                true,
            ));
        let file = ws.def_file(
            "vendor/self.lua",
            r#"
            local function opaque(g) end
            local control = {left={{comparator='<'}}}
            local groups = {left={{comparator='<'}}}
            if control then print(1) end
            opaque(groups)
        "#,
        );
        let model = ws.analysis.semantic_model(file);
        assert!(model.db().is_library_file(file));
        let stable = |name: &str| {
            let decl = model
                .file_facts()
                .unwrap()
                .decls
                .iter()
                .find(|d| d.name == name)
                .unwrap();
            stable_record_use(&model, &decl.id)
        };
        assert!(stable("control"));
        assert!(!stable("groups"));
    }
}
