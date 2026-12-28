//! # undefined_field: accesses fields that do not exist on a named type
//!
//! M0+: when `resolve_member` returns no result, decide whether to allow based on the prefix type:
//! - Skip Any/Unknown/Table/TableConst (unbound)/Userdata/Global/unconstrained TplRef;
//! - Allow array integer keys; `table<K,V>` checks key type compatibility with K;
//! - Named types: report statically missing members; allow `m[expr]` (string keys) / `[]` inside conditional expressions (except enum);
//! - Enum bound to a table literal: static keys must match an enum member name/value, otherwise report;
//! - Class runtime value bound to a table literal: check against the class member surface.

use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaDocType, LuaExpr, LuaIndexExpr, LuaIndexKey, LuaSyntaxKind,
    LuaTokenKind,
};
use rowan::TextRange;

use crate::DiagnosticCode;
use crate::semantic_db::def::{
    Decl, DeclKind, ModuleExport, SemanticId, TypeDef, TypeDefKind, TypeVisibility,
};
use crate::semantic_model::SemanticModel;
use crate::semantic_model::type_check::is_compatible;
use crate::semantic_model::type_eval::expand_alias_branches;
use crate::{FileId, InFiled, LuaMemberKey, LuaType, LuaTypeDeclId};

use super::{CheckContext, Checker};

pub struct UndefinedFieldChecker;

impl Checker for UndefinedFieldChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::UndefinedField];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        for index_expr in root.descendants().filter_map(LuaIndexExpr::cast) {
            check_index(context, semantic_model, &index_expr);
        }
    }
}

fn check_index(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    index_expr: &LuaIndexExpr,
) {
    let Some(resolved) = semantic_model.resolve_member(index_expr) else {
        return;
    };
    // The member exists, but only in declarations hidden by `---@version`.
    // Report it instead of silently accepting an API that is absent from this runtime.
    if semantic_model.is_version_hidden_member_access(index_expr) {
        // A definition may introduce a member for another runtime version.
        // Other writes still need the ordinary member and index-key checks below.
        if is_definition_index_expr(index_expr) {
            return;
        }
        if let Some(index_key) = index_expr.get_index_key() {
            context.add_diagnostic(
                DiagnosticCode::UndefinedField,
                index_key
                    .get_range()
                    .unwrap_or_else(|| index_expr.get_range()),
                t!(
                    "Undefined field: `%{name}`",
                    name = index_key.get_path_part()
                ),
            );
        }
        return;
    }
    if resolved.member_id.as_ref().is_some_and(|id| {
        // Index navigation can select the signature without proving its domain
        // accepts this key. Only an explicit field bypasses key validation.
        match id {
            SemanticId::Member(key) => semantic_model
                .file_facts_of(key.file_id)
                .and_then(|facts| facts.member_by_id(id))
                .is_none_or(|member| member.index_key_syntax.is_none()),
            _ => true,
        }
    }) {
        return;
    }
    let Some(prefix) = index_expr.get_prefix_expr() else {
        return;
    };
    if let LuaExpr::NameExpr(name_expr) = &prefix
        && name_expr.get_name_text().is_some_and(|name| {
            matches!(
                name.as_str(),
                "table" | "string" | "math" | "io" | "os" | "coroutine" | "utf8" | "bit32"
            )
        })
    {
        return;
    }
    let prefix_ty = match &prefix {
        LuaExpr::NameExpr(name_expr) => semantic_model
            .resolve_name(name_expr.get_position())
            .map(|decl| semantic_model.type_of_decl_at(&decl, name_expr.get_position()))
            .unwrap_or_else(|| semantic_model.type_of_expr(prefix.get_syntax_id())),
        _ => semantic_model.type_of_expr(prefix.get_syntax_id()),
    };
    if is_invalid_prefix_type(&prefix_ty) {
        return;
    }
    let Some(index_key) = index_expr.get_index_key() else {
        return;
    };
    if is_valid_member(semantic_model, &prefix_ty, &prefix, index_expr, &index_key) {
        return;
    }
    context.add_diagnostic(
        DiagnosticCode::UndefinedField,
        index_key
            .get_range()
            .unwrap_or_else(|| index_expr.get_range()),
        t!(
            "Undefined field: `%{name}`",
            name = index_key.get_path_part()
        ),
    );
}

/// Whether the index expression is a declaration/assignment target rather than a read.
fn is_definition_index_expr(index_expr: &LuaIndexExpr) -> bool {
    let mut current = index_expr.syntax().clone();
    while let Some(parent) = current.parent() {
        if LuaIndexExpr::cast(parent.clone()).is_some() {
            current = parent;
            continue;
        }
        if parent.kind() == LuaSyntaxKind::FuncStat.into() {
            return true;
        }
        if let Some(assign) = LuaAssignStat::cast(parent) {
            let (vars, _) = assign.get_var_and_expr_list();
            return vars
                .iter()
                .any(|var| var.syntax().text_range() == current.text_range());
        }
        break;
    }
    false
}

fn is_invalid_prefix_type(ty: &LuaType) -> bool {
    match ty {
        LuaType::Any
        | LuaType::Unknown
        | LuaType::Table
        | LuaType::Userdata
        | LuaType::Global
        | LuaType::String
        | LuaType::Integer
        | LuaType::Number
        | LuaType::Boolean
        | LuaType::Function
        | LuaType::Thread
        | LuaType::StringConst(_)
        | LuaType::IntegerConst(_)
        | LuaType::FloatConst(_)
        | LuaType::BooleanConst(_)
        | LuaType::DocStringConst(_)
        | LuaType::DocIntegerConst(_)
        | LuaType::DocBooleanConst(_) => true,
        LuaType::TplRef(tpl) => tpl.get_constraint().is_none(),
        LuaType::Instance(instance) => is_invalid_prefix_type(instance.get_base()),
        _ => false,
    }
}

/// Follows alias definitions until a non-alias type is reached. Returns `None` when the
/// input is not an alias (or when an alias cycle/unresolved target prevents expansion).
fn expand_alias_type(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> Option<LuaType> {
    let mut current = ty.clone();
    let mut visited = Vec::new();
    loop {
        let id = match &current {
            LuaType::Ref(id) | LuaType::Def(id) => id.clone(),
            _ => {
                return if visited.is_empty() {
                    None
                } else {
                    Some(current)
                };
            }
        };
        let def = semantic_model.type_def_of(&id)?;
        if def.kind != TypeDefKind::Alias {
            return if visited.is_empty() {
                None
            } else {
                Some(current)
            };
        }
        if visited.contains(&id) {
            return None;
        }
        visited.push(id.clone());
        current = semantic_model.alias_target(&def)?;
    }
}

fn is_valid_member(
    semantic_model: &SemanticModel<'_>,
    prefix_ty: &LuaType,
    prefix: &LuaExpr,
    index_expr: &LuaIndexExpr,
    index_key: &LuaIndexKey,
) -> bool {
    // Aliases do not have their own member surface; expand before checking so an alias to
    // `unknown`/`any`/`table`/a class/object behaves like the target type.
    if let Some(expanded) = expand_alias_type(semantic_model, prefix_ty) {
        return is_valid_member(semantic_model, &expanded, prefix, index_expr, index_key);
    }
    match prefix_ty {
        LuaType::TableConst(table) => {
            if let Some(key) = static_member_key(semantic_model, index_key)
                && semantic_model
                    .member_info(prefix_ty, &key)
                    .is_some_and(|info| !info.typ.is_nil())
            {
                return true;
            }
            let Some((decl, def)) = table_binding(semantic_model, table.file_id, table.value)
            else {
                // Unbound table: a local export table is still checked against the export surface (old check_export semantics).
                return !is_export_surface_missing(semantic_model, table, index_key);
            };
            // Members of std built-in tables (table/string/...) are not checked for undefined fields.
            if matches!(
                def.name.as_str(),
                "table" | "string" | "math" | "io" | "os" | "coroutine" | "utf8" | "bit32"
            ) {
                return true;
            }
            match def.kind {
                TypeDefKind::Enum => enum_table_access(semantic_model, &decl, &def, index_key),
                // An alias owns no members, so this dispatch is what expands it to its target
                // (`---@alias List {string}` must behave like `{string}`). Calling
                // `valid_named_member` directly would look up members on the alias itself and
                // reject every access.
                TypeDefKind::Class | TypeDefKind::Alias => {
                    let class_ty = class_lua_type(&def);
                    is_valid_member(semantic_model, &class_ty, prefix, index_expr, index_key)
                }
            }
        }
        LuaType::Array(_) => {
            let key_ty = key_type(semantic_model, index_key);
            numeric_key_expanded(semantic_model, &key_ty)
                || is_unknown_key(&key_ty)
                || in_conditional_statement(index_expr)
        }
        LuaType::Generic(generic) => {
            let base = generic.get_base_type_id();
            if base.get_name() != "table" {
                return valid_named_member(
                    semantic_model,
                    prefix_ty,
                    prefix,
                    index_expr,
                    index_key,
                );
            }
            let params = generic.get_params();
            let raw_key = key_type(semantic_model, index_key);
            let key_ty = if is_dictionary_write(index_expr) {
                // The existing matcher rejects nil-only writes but may accept a
                // union with a valid key. Do not relax or tighten that policy.
                resolve_generic_param(semantic_model, &raw_key)
            } else {
                // Reading t[nil] returns nil, so only check non-nil alternatives.
                let key = dictionary_read_key(semantic_model, raw_key);
                if key.is_never() {
                    // A nil-only or already empty key type has no alternatives left.
                    return true;
                }
                key
            };
            if is_unknown_key(&key_ty) || is_unconstrained_generic_name(semantic_model, &key_ty) {
                return true;
            }
            params
                .first()
                .is_some_and(|table_key| key_matches(semantic_model, &key_ty, table_key))
                || in_conditional_statement(index_expr)
        }
        LuaType::Ref(_) | LuaType::Def(_) => {
            valid_named_member(semantic_model, prefix_ty, prefix, index_expr, index_key)
        }
        LuaType::Intersection(intersection) => intersection.get_types().iter().any(|component| {
            is_valid_member(semantic_model, component, prefix, index_expr, index_key)
        }),
        LuaType::Union(union) => union.iter().any(|component| {
            is_valid_member(semantic_model, component, prefix, index_expr, index_key)
        }),
        LuaType::Object(_) => {
            let key_ty = key_type(semantic_model, index_key);
            if is_unknown_key(&key_ty) || matches!(index_key, LuaIndexKey::Expr(_)) {
                return true;
            }
            if let Some(key) = static_member_key(semantic_model, index_key) {
                return semantic_model.member_info(prefix_ty, &key).is_some();
            }
            false
        }
        _ => true,
    }
}

fn valid_named_member(
    semantic_model: &SemanticModel<'_>,
    prefix_ty: &LuaType,
    prefix: &LuaExpr,
    index_expr: &LuaIndexExpr,
    index_key: &LuaIndexKey,
) -> bool {
    // Generic parameter (projected as Ref("T") in M0 scenarios): decide using the constraint type.
    let prefix_ty = resolve_generic_param(semantic_model, prefix_ty);
    if is_unconstrained_generic_name(semantic_model, &prefix_ty) {
        return true;
    }

    // Mapped type instance (`Required<T> = { [K in keyof T]: ... }`): allow any static key.
    if let Some(def) = named_type_def(semantic_model, &prefix_ty)
        && is_mapped_alias(semantic_model, &def)
    {
        return true;
    }

    // Accessing an enum variable member via `.` is reported (enum is a value, not a table).
    if let Some(def) = named_type_def(semantic_model, &prefix_ty)
        && def.kind == TypeDefKind::Enum
    {
        // Only the enum's runtime table exposes constructor keys. An enum-typed
        // value resolves to None and remains invalid, including in conditions.
        return enum_runtime_decl(semantic_model, prefix)
            .is_some_and(|decl| enum_table_access(semantic_model, decl, &def, index_key));
    }

    let key_ty = key_type(semantic_model, index_key);
    if crate::semantic_model::inherited_index::lookup(semantic_model, &prefix_ty, &key_ty).is_some()
    {
        return true;
    }
    // Index signatures on named types: `@field [string]` / `@field [integer]`.
    if semantic_model
        .applicable_index_infos(&prefix_ty, &key_ty)
        .is_ok_and(|infos| !infos.is_empty())
    {
        return true;
    }

    // Static members are checked directly against the member surface.
    if let Some(key) = static_member_key(semantic_model, index_key)
        && semantic_model.member_info(&prefix_ty, &key).is_some()
    {
        return true;
    }
    if is_unknown_key(&key_ty) {
        return true;
    }
    // `m[expr]`: dynamic string / enum alias / enum member table identity keys are allowed broadly on named types (keyof/enum parameter scenarios).
    if matches!(index_key, LuaIndexKey::Expr(_))
        && (string_key_expanded(semantic_model, &key_ty)
            || is_enum_like_key(semantic_model, &key_ty)
            || matches!(key_ty, LuaType::TableConst(_)))
    {
        return true;
    }
    // `[]` inside a conditional expression is allowed broadly (old check_field semantics).
    in_conditional_statement(index_expr) && has_bracket(index_expr)
}

fn enum_table_access(
    semantic_model: &SemanticModel<'_>,
    decl: &Decl,
    _def: &TypeDef,
    index_key: &LuaIndexKey,
) -> bool {
    // Preserve permissive handling of expression keys before static lookup;
    // static_member_key below is never asked to resolve a dynamic expression.
    if matches!(index_key, LuaIndexKey::Expr(_)) {
        return true;
    }
    // Constructor members are owned by the table syntax, not by its variable
    // declaration. Query that runtime surface in the declaration's source file.
    if let Some(value) = decl.value_expr_syntax
        && let Some(key) = static_member_key(semantic_model, index_key)
        && semantic_model
            .member_info(
                &LuaType::TableConst(InFiled::new(decl.file_id, value.get_range())),
                &key,
            )
            .is_some()
    {
        return true;
    }
    // Keep the existing declaration-owned member/value fallback for entries
    // attached outside the constructor. Constructor keys take precedence above;
    // this fallback preserves the checker's prior acceptance policy.
    let key_text = index_key.get_path_part();
    let mut accepted: Vec<String> = Vec::new();
    for member_ref in semantic_model.members_of_owner(&decl.id).iter() {
        accepted.push(member_ref.name.to_string());
        if let Some(facts) = semantic_model.file_facts_of(member_ref.file_id)
            && let Some(member) = facts.member_by_id(&member_ref.id)
            && let Some(value_syntax) = member.value_syntax
            && let Some(node) = semantic_model
                .syntax_tree_of(member_ref.file_id)
                .and_then(|tree| value_syntax.to_node_from_root(&tree.get_red_root()))
        {
            let raw = node.text().to_string();
            accepted.push(raw.trim_matches(['"', '\'']).to_string());
        }
    }
    accepted.iter().any(|text| text == &key_text)
}

/// Finds the declaration and the type definition bound to a TableConst.
fn table_binding(
    semantic_model: &SemanticModel<'_>,
    file_id: FileId,
    range: TextRange,
) -> Option<(Decl, TypeDef)> {
    let facts = semantic_model.file_facts_of(file_id)?;
    let decl = facts.decl_by_value_range(range)?;
    let def = facts
        .type_defs_by_owner_syntax(decl.owner_syntax?)
        .next()?
        .clone();
    Some((decl.clone(), def))
}

fn class_lua_type(def: &TypeDef) -> LuaType {
    match def.visibility {
        TypeVisibility::Public => LuaType::Ref(LuaTypeDeclId::global(&def.full_name)),
        _ => LuaType::Def(LuaTypeDeclId::file(def.file_id, &def.full_name)),
    }
}

fn key_type(semantic_model: &SemanticModel<'_>, key: &LuaIndexKey) -> LuaType {
    match key {
        LuaIndexKey::Name(_) | LuaIndexKey::String(_) => LuaType::String,
        LuaIndexKey::Integer(_) | LuaIndexKey::Idx(_) => LuaType::Integer,
        LuaIndexKey::Expr(expr) => semantic_model.type_of_expr(expr.get_syntax_id()),
    }
}

fn is_unknown_key(ty: &LuaType) -> bool {
    matches!(
        ty,
        LuaType::Any | LuaType::Unknown | LuaType::Never | LuaType::Table
    ) || matches!(ty, LuaType::Generic(_))
        || matches!(ty, LuaType::TplRef(tpl) if tpl.get_constraint().is_none())
}

fn is_string_key(ty: &LuaType) -> bool {
    match ty {
        LuaType::String
        | LuaType::StringConst(_)
        | LuaType::DocStringConst(_)
        | LuaType::StrTplRef(_) => true,
        LuaType::Union(union) => union.iter().any(is_string_key),
        _ => false,
    }
}

/// String keys may be named aliases (including aliases inside unions).
/// Track visited definitions so recursive aliases cannot loop indefinitely.
fn string_key_expanded(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> bool {
    // This is an existential query: one reachable string branch is enough.
    // A work queue visits each alias once, so long finite chains resolve while
    // cycles with no string branch terminate without claiming a match.
    let mut pending = vec![ty.clone()];
    let mut visited = hashbrown::HashSet::new();
    while let Some(ty) = pending.pop() {
        if is_string_key(&ty) {
            return true;
        }
        match &ty {
            LuaType::Union(union) => pending.extend(union.iter().cloned()),
            LuaType::MultiLineUnion(union) => pending.push(union.to_union()),
            LuaType::Ref(id) | LuaType::Def(id) if visited.insert(id.clone()) => {
                if let Some(def) = named_type_def(semantic_model, &ty)
                    && def.kind == TypeDefKind::Alias
                    && let Some(target) = semantic_model.alias_target(&def)
                {
                    pending.push(target);
                }
            }
            _ => {}
        }
    }
    false
}

/// Numeric key after alias expansion (`IntegerPartIndex = 1|2`, `NewKey: integer`).
fn numeric_key_expanded(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> bool {
    numeric_key_expanded_inner(semantic_model, ty, &mut Vec::new())
}

fn numeric_key_expanded_inner(
    semantic_model: &SemanticModel<'_>,
    ty: &LuaType,
    visited: &mut Vec<LuaTypeDeclId>,
) -> bool {
    let id = match ty {
        LuaType::Number
        | LuaType::Integer
        | LuaType::IntegerConst(_)
        | LuaType::FloatConst(_)
        | LuaType::DocIntegerConst(_) => return true,
        LuaType::Union(union) => {
            return union
                .iter()
                .any(|part| numeric_key_expanded_inner(semantic_model, part, visited));
        }
        LuaType::MultiLineUnion(union) => {
            return union
                .iter()
                .any(|part| numeric_key_expanded_inner(semantic_model, part, visited));
        }
        LuaType::Ref(id) | LuaType::Def(id) => id,
        _ => return false,
    };
    let Some(def) = semantic_model.type_def_of(id) else {
        return false;
    };
    // A union only needs one numeric member. Visiting each definition once across
    // all branches finds that member and stops cycles.
    if visited.contains(id) {
        return false;
    }
    visited.push(id.clone());
    match def.kind {
        TypeDefKind::Alias => semantic_model
            .alias_target(&def)
            .is_some_and(|target| numeric_key_expanded_inner(semantic_model, &target, visited)),
        TypeDefKind::Class => semantic_model
            .base_types(&def.type_decl_id())
            .iter()
            .any(|ty| matches!(ty, LuaType::Integer | LuaType::Number)),
        TypeDefKind::Enum => is_compatible(semantic_model, ty, &LuaType::Number),
    }
}

/// In map[id].field = value only the field is written. The map lookup is a read.
fn is_dictionary_write(index: &LuaIndexExpr) -> bool {
    index.get_parent::<LuaIndexExpr>().is_none() && is_definition_index_expr(index)
}

/// Return the non-nil alternatives of a dictionary read key.
fn dictionary_read_key(model: &SemanticModel<'_>, key: LuaType) -> LuaType {
    // T? must become T before we can resolve a generic constraint.
    let key = non_nil_key(model, key);
    let resolved = resolve_generic_param(model, &key);
    if resolved == key {
        key
    } else {
        // The constraint itself can also contain nil.
        non_nil_key(model, resolved)
    }
}

fn non_nil_key(model: &SemanticModel<'_>, key: LuaType) -> LuaType {
    let expanded = expand_alias_type(model, &key).unwrap_or(key);
    // filter_components only descends into ordinary unions.
    let flattened = match expanded {
        LuaType::MultiLineUnion(union) => union.to_union(),
        other => other,
    };
    // A union member can itself be an alias for a nullable type.
    let resolved = match flattened {
        LuaType::Union(_) => expand_alias_branches(model, &flattened).unwrap_or(flattened),
        other => other,
    };
    resolved.filter_components(|part| !part.is_nil())
}

/// Whether `key` can be a key of `table<K,V>` (M0: basic expansion of string/integer and unions/aliases).
fn key_matches(semantic_model: &SemanticModel<'_>, key: &LuaType, table_key: &LuaType) -> bool {
    if table_key.is_unknown() || table_key.is_any() {
        return true;
    }
    if let Some(expanded) = expand_alias_type(semantic_model, key) {
        return key_matches(semantic_model, &expanded, table_key);
    }
    match table_key {
        LuaType::String | LuaType::StringConst(_) | LuaType::DocStringConst(_) => {
            string_key_expanded(semantic_model, key)
        }
        LuaType::Integer
        | LuaType::Number
        | LuaType::IntegerConst(_)
        | LuaType::DocIntegerConst(_) => numeric_key_expanded(semantic_model, key),
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .any(|k| key_matches(semantic_model, key, k)),
        LuaType::Ref(_) | LuaType::Def(_) => {
            // An alias of a primitive key domain follows the same rule as that primitive.
            if let Some(domain @ (LuaType::Number | LuaType::Integer | LuaType::String)) =
                expand_alias_type(semantic_model, table_key)
            {
                return key_matches(semantic_model, key, &domain);
            }
            // Literal domains must still match their value, and classes use their declared compatibility.
            is_compatible(semantic_model, key, table_key)
        }
        _ => true,
    }
}

/// Unconstrained generic parameter name (`Ref("T")` with no constraint on T in the signature): allow any member access.
fn is_unconstrained_generic_name(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> bool {
    let id = match ty {
        LuaType::Ref(id) | LuaType::Def(id) => id,
        _ => return false,
    };
    if named_type_def(semantic_model, ty).is_some() {
        return false;
    }
    let name = id.get_name();
    semantic_model
        .file_facts()
        .is_some_and(|facts| facts.is_unconstrained_generic_name(name))
}

fn named_type_def(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> Option<TypeDef> {
    let id = match ty {
        LuaType::Ref(id) | LuaType::Def(id) => id,
        LuaType::Generic(generic) => {
            return named_type_def(semantic_model, &LuaType::Ref(generic.get_base_type_id()));
        }
        _ => return None,
    };
    semantic_model.type_def_of(id)
}

/// Whether the alias target is a mapped type (`{ [K in keyof T]: ... }`).
fn is_mapped_alias(semantic_model: &SemanticModel<'_>, def: &TypeDef) -> bool {
    let Some(syntax) = def.alias_type else {
        return false;
    };
    let Some(tree) = semantic_model.syntax_tree_of(def.file_id) else {
        return false;
    };
    let Some(node) = syntax.to_node_from_root(&tree.get_red_root()) else {
        return false;
    };
    matches!(LuaDocType::cast(node), Some(LuaDocType::Mapped(_)))
}

/// Resolve the declaration of an enum runtime table (`Enum.A`), excluding enum-typed values (`p.a`).
/// Both global and local enum runtime tables count as direct references; pure `---@type` variables do not.
fn enum_runtime_decl<'db>(
    semantic_model: &SemanticModel<'db>,
    prefix: &LuaExpr,
) -> Option<&'db Decl> {
    let LuaExpr::NameExpr(name_expr) = prefix else {
        return None;
    };
    let decl_id = semantic_model.resolve_name(name_expr.get_position())?;
    let SemanticId::Decl(decl_key) = &decl_id else {
        return None;
    };
    // Globals can resolve to a declaration in another file. Use that file's
    // facts to distinguish the enum's runtime table from an enum-typed value.
    let facts = semantic_model.file_facts_of(decl_key.file_id)?;
    let decl = facts.decl_by_id(&decl_id)?;
    if decl.doc_type_syntax.is_some()
        || !matches!(decl.kind, DeclKind::Global | DeclKind::Local { .. })
    {
        return None;
    }
    let syntax = decl.value_expr_syntax?;
    let tree = semantic_model.syntax_tree_of(decl.file_id)?;
    let node = syntax.to_node_from_root(&tree.get_red_root())?;
    matches!(LuaExpr::cast(node), Some(LuaExpr::TableExpr(_))).then_some(decl)
}

/// Generic parameter projection fallback (`Ref("T")`): replace with the constraint type declared in the signature doc.
fn resolve_generic_param<'a>(semantic_model: &'a SemanticModel<'_>, ty: &'a LuaType) -> LuaType {
    let id = match ty {
        LuaType::Ref(id) | LuaType::Def(id) => id,
        _ => return ty.clone(),
    };
    if named_type_def(semantic_model, ty).is_some() {
        return ty.clone();
    }
    let name = id.get_name();
    let Some(facts) = semantic_model.file_facts() else {
        return ty.clone();
    };
    if let Some((_, param)) = facts.generic_param_constraints(name).next()
        && let Some(constraint) = param.constraint
    {
        return semantic_model.doc_type_lua(constraint);
    }
    ty.clone()
}

/// Whether a dynamic key is an enum alias / enum union (`event[EventName]`).
fn is_enum_like_key(semantic_model: &SemanticModel<'_>, key_ty: &LuaType) -> bool {
    is_enum_like_key_inner(semantic_model, key_ty, &mut Vec::new())
}

fn is_enum_like_key_inner(
    semantic_model: &SemanticModel<'_>,
    key_ty: &LuaType,
    visited: &mut Vec<LuaTypeDeclId>,
) -> bool {
    match key_ty {
        LuaType::Ref(_) | LuaType::Def(_) => {
            let Some(def) = named_type_def(semantic_model, key_ty) else {
                return false;
            };
            let id = match key_ty {
                LuaType::Ref(id) | LuaType::Def(id) => id,
                _ => return false,
            };
            if visited.contains(id) {
                return false;
            }
            visited.push(id.clone());
            match def.kind {
                TypeDefKind::Enum => true,
                TypeDefKind::Alias => semantic_model
                    .alias_target(&def)
                    .is_some_and(|target| is_enum_like_key_inner(semantic_model, &target, visited)),
                TypeDefKind::Class => false,
            }
        }
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .any(|component| is_enum_like_key_inner(semantic_model, component, visited)),
        _ => false,
    }
}

/// An unbound TableConst that is the current file's module export table should report UndefinedField for missing members.
fn is_export_surface_missing(
    semantic_model: &SemanticModel<'_>,
    table: &InFiled<TextRange>,
    index_key: &LuaIndexKey,
) -> bool {
    let Some(facts) = semantic_model.file_facts_of(table.file_id) else {
        return false;
    };
    let ModuleExport::Decl { decl, .. } = &facts.module_export else {
        return false;
    };
    let Some(export_decl) = facts.decl_by_id(decl) else {
        return false;
    };
    if export_decl
        .value_expr_syntax
        .is_none_or(|syntax| syntax.get_range() != table.value)
    {
        return false;
    }
    // The export table's own member surface (`export.aaa()` scenario).
    let export_ty = LuaType::TableConst(table.clone());
    if let Some(key) = static_member_key(semantic_model, index_key) {
        return semantic_model.member_info(&export_ty, &key).is_none();
    }
    // Dynamic keys are not checked against the export surface.
    false
}

fn static_member_key(
    semantic_model: &SemanticModel<'_>,
    key: &LuaIndexKey,
) -> Option<LuaMemberKey> {
    match key {
        LuaIndexKey::Name(name) => Some(LuaMemberKey::Name(name.get_name_text().into())),
        LuaIndexKey::String(string) => Some(LuaMemberKey::Name(string.get_value().into())),
        LuaIndexKey::Integer(integer) => match integer.get_number_value() {
            emmylua_parser::NumberResult::Int(idx) => Some(LuaMemberKey::Integer(idx)),
            _ => None,
        },
        LuaIndexKey::Idx(idx) => Some(LuaMemberKey::Integer(*idx as i64)),
        LuaIndexKey::Expr(expr) => match semantic_model.type_of_expr(expr.get_syntax_id()) {
            LuaType::StringConst(s) | LuaType::DocStringConst(s) => {
                Some(LuaMemberKey::Name(s.as_ref().clone()))
            }
            LuaType::IntegerConst(i) | LuaType::DocIntegerConst(i) => {
                Some(LuaMemberKey::Integer(i))
            }
            _ => None,
        },
    }
}

fn has_bracket(index_expr: &LuaIndexExpr) -> bool {
    index_expr
        .syntax()
        .children_with_tokens()
        .any(|child| child.kind() == LuaTokenKind::TkLeftBracket.into())
}

/// Whether the node is in the condition expression of an if/while/for/repeat statement.
fn in_conditional_statement(index_expr: &LuaIndexExpr) -> bool {
    let range = index_expr.get_range();
    for ancestor in index_expr.syntax().ancestors() {
        let kind: LuaSyntaxKind = ancestor.kind().into();
        match kind {
            LuaSyntaxKind::IfStat => {
                if let Some(condition) = emmylua_parser::LuaIfStat::cast(ancestor)
                    .and_then(|stat| stat.get_condition_expr())
                    && condition.get_range().contains_range(range)
                {
                    return true;
                }
            }
            LuaSyntaxKind::WhileStat => {
                if let Some(condition) = emmylua_parser::LuaWhileStat::cast(ancestor)
                    .and_then(|stat| stat.get_condition_expr())
                    && condition.get_range().contains_range(range)
                {
                    return true;
                }
            }
            LuaSyntaxKind::ElseIfClauseStat => {
                if let Some(condition) = emmylua_parser::LuaElseIfClauseStat::cast(ancestor)
                    .and_then(|stat| stat.get_condition_expr())
                    && condition.get_range().contains_range(range)
                {
                    return true;
                }
            }
            LuaSyntaxKind::RepeatStat => {
                if let Some(condition) = emmylua_parser::LuaRepeatStat::cast(ancestor)
                    .and_then(|stat| stat.get_condition_expr())
                    && condition.get_range().contains_range(range)
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nullable_dictionary_read_keys_distinguish_assignment_targets() {
        // The diagnostic driver can skip definitions. Check both sides directly.
        let mut ws = crate::VirtualWorkspace::new();
        let file = ws.def(
            r#"
            ---@alias Id string|integer
            ---@class Entry
            ---@field field integer
            ---@param map table<Id, Entry>
            ---@param id Id?
            ---@param entries table<string, integer>
            ---@param key nil
            ---@param maybe string?
            local function update(entries, key, maybe, map, id)
                entries[key] = entries[key]
                entries[maybe] = entries[maybe]
                map[id].field = 1
            end
            "#,
        );
        let model = ws.analysis.semantic_model(file);
        let checks: Vec<_> = model
            .chunk()
            .unwrap()
            .descendants::<LuaIndexExpr>()
            .filter(|index| matches!(index.get_index_key(), Some(LuaIndexKey::Expr(_))))
            .map(|index| {
                let prefix = index.get_prefix_expr().unwrap();
                let ty = model.type_of_expr(prefix.get_syntax_id());
                let key = index.get_index_key().unwrap();
                let valid = is_valid_member(&model, &ty, &prefix, &index, &key);
                let usage = if is_dictionary_write(&index) {
                    "write"
                } else {
                    "read"
                };
                (format!("{usage} {}", index.syntax().text()), valid)
            })
            .collect();
        // The existing string index checker accepts a union with a string alternative.
        assert_eq!(
            checks,
            [
                ("write entries[key]".to_owned(), false),
                ("read entries[key]".to_owned(), true),
                ("write entries[maybe]".to_owned(), true),
                ("read entries[maybe]".to_owned(), true),
                ("read map[id]".to_owned(), true),
            ]
        );
    }
}
