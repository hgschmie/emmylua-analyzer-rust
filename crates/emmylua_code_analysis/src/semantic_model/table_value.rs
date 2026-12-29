//! Constructor values and inferred field contracts for whole-table checks.

use std::cell::OnceCell;

use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaAstToken, LuaCallExpr, LuaExpr, LuaForRangeStat, LuaIndexExpr,
    LuaLocalStat, LuaSyntaxKind, LuaSyntaxNode, LuaTableExpr, UnaryOperator,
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
use crate::{InFiled, LuaMemberKey, LuaType, SemanticId};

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
    let Some(tree) = model.syntax_tree() else {
        return false;
    };
    let root = tree.get_red_root();
    let references = model.decl_references(&decl.id);
    if references.is_empty() {
        return false;
    }
    // Preserve the established direct-argument rule, including whole lists
    // passed to validators, wrappers and user-defined iterators.
    if references.iter().all(|syntax| {
        syntax
            .to_node_from_root(&root)
            .and_then(|node| enclosing_argument_value(node).parent())
            .is_some_and(|parent| parent.kind() == LuaSyntaxKind::CallArgList.into())
    }) {
        return true;
    }
    // Only extend the rule for records inside a collection. Standalone
    // mutable records retain their existing field contracts.
    nested
        && references.iter().all(|syntax| {
            syntax
                .to_node_from_root(&root)
                .is_some_and(|node| stable_record_use(model, &root, node))
        })
}

/// Follow every binding that might expose a row, including multiple returns
/// and custom iterator variables. A write through any of them invalidates it.
fn stable_record_use(model: &SemanticModel, root: &LuaSyntaxNode, node: LuaSyntaxNode) -> bool {
    let mut pending = vec![node];
    let mut seen = HashSet::new();
    while let Some(node) = pending.pop() {
        let Some(bindings) = record_bindings(model, node) else {
            return false;
        };
        for position in bindings {
            if !seen.insert(position) {
                continue;
            }
            let Some(decl) = model
                .file_facts()
                .and_then(|facts| facts.decl_at_offset(position))
            else {
                return false;
            };
            for syntax in model.decl_references(&decl.id).iter() {
                let Some(reference) = syntax.to_node_from_root(root) else {
                    return false;
                };
                pending.push(reference);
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

/// Return the full indexed read. Using the table as a key is not a prefix read.
fn indexed_read(mut node: LuaSyntaxNode) -> Option<LuaSyntaxNode> {
    let mut parent = node.parent()?;
    while let Some(index) = LuaIndexExpr::cast(parent.clone()) {
        if index.get_prefix_expr()?.syntax() != &node {
            return None;
        }
        node = parent;
        parent = node.parent()?;
    }
    Some(node)
}

/// Return possible aliases, an empty list for a consumed read, or None for
/// a mutation, an escape or an unrecognized use. Follow the expression up
/// to its consumer because calls and short-circuit operators can return a row.
fn record_bindings(model: &SemanticModel, mut node: LuaSyntaxNode) -> Option<Vec<TextSize>> {
    loop {
        node = indexed_read(node)?;
        let parent = node.parent()?;
        if is_condition(&parent) || parent.kind() == LuaSyntaxKind::CallExprStat.into() {
            return Some(Vec::new());
        }
        match LuaExpr::cast(parent.clone()) {
            Some(LuaExpr::UnaryExpr(expr))
                if expr.get_op_token()?.get_op() == UnaryOperator::OpNot =>
            {
                return Some(Vec::new());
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
                return Some(Vec::new());
            }
            Some(LuaExpr::ParenExpr(_) | LuaExpr::BinaryExpr(_) | LuaExpr::UnaryExpr(_)) => {
                node = parent;
                continue;
            }
            _ => {}
        }
        if parent.kind() == LuaSyntaxKind::CallArgList.into() {
            let call = LuaCallExpr::cast(parent.parent()?)?;
            if writes_table(model, call.get_prefix_expr()?) {
                return None;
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
            return Some(
                names
                    .take(if multiple { usize::MAX } else { 1 })
                    .map(|name| name.get_position())
                    .collect(),
            );
        }
        if let Some(loop_stat) = LuaForRangeStat::cast(parent.clone()) {
            // A custom iterator may yield the row in any position.
            return Some(
                loop_stat
                    .get_var_name_list()
                    .map(|name| name.get_position())
                    .collect(),
            );
        }
        if parent.kind() == LuaSyntaxKind::ReturnStat.into() {
            // A scalar field cannot leak the row. Unknown and table-valued
            // returns must keep the mutable contract.
            let index = LuaIndexExpr::cast(node)?;
            let ty = model.type_of_expr(index.get_syntax_id());
            if ty.is_string() || ty.is_boolean() || ty.is_number() {
                return Some(Vec::new());
            }
        }
        return None;
    }
}

/// The builtin resolver follows rawset aliases. Qualified table functions
/// need their own lookup. Do not trust a local initializer after reassignment.
fn writes_table(model: &SemanticModel, mut callee: LuaExpr) -> bool {
    if model
        .resolves_to_builtin(callee.clone(), "rawset")
        .is_some()
    {
        return true;
    }
    let mut seen = HashSet::new();
    while let LuaExpr::NameExpr(name) = &callee {
        let Some(decl) = model.resolve_name(name.get_position()) else {
            return false;
        };
        if model
            .flow_tree()
            .is_some_and(|tree| tree.has_decl_assignment(&decl))
        {
            return true;
        }
        if !seen.insert(decl.clone()) {
            return false;
        }
        let Some(initializer) = model
            .file_facts()
            .and_then(|f| f.decl_by_id(&decl))
            .and_then(|d| d.value_expr_syntax)
            .and_then(|id| id.to_node_from_root(&model.syntax_tree()?.get_red_root()))
            .and_then(LuaExpr::cast)
        else {
            return false;
        };
        callee = initializer;
    }
    let LuaExpr::IndexExpr(index) = callee else {
        return false;
    };
    let mutator = index
        .get_index_key()
        .is_some_and(|key| matches!(key.get_path_part().as_str(), "insert" | "move"));
    mutator
        && index
            .get_prefix_expr()
            .is_some_and(|table| model.resolves_to_builtin(table, "table").is_some())
}
