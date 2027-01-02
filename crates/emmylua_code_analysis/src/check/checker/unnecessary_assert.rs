//! # unnecessary_assert —— `assert()` conditions that are always truthy / always falsy
//!
//! Driven by value-range predicates (`is_always_truthy/is_always_falsy`); syntax + types only.

use emmylua_parser::{LuaAstNode, LuaCallExpr, LuaDocType, LuaExpr, LuaIndexExpr, LuaLiteralToken};

use crate::DiagnosticCode;
use crate::LuaType;
use crate::semantic_model::SemanticModel;

use super::{CheckContext, Checker};

pub struct UnnecessaryAssertChecker;

impl Checker for UnnecessaryAssertChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::UnnecessaryAssert];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        for call_expr in root.descendants().filter_map(LuaCallExpr::cast) {
            if call_expr.is_assert() {
                check_assert_rule(context, semantic_model, &call_expr);
            }
        }
    }
}

fn check_assert_rule(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    call_expr: &LuaCallExpr,
) {
    let Some(args) = call_expr.get_args_list() else {
        return;
    };
    let Some(first_expr) = args.get_args().next() else {
        return;
    };
    let expr_type = doc_literal_type(semantic_model, &first_expr).unwrap_or_else(|| {
        semantic_model.type_of_expr_at(first_expr.get_syntax_id(), first_expr.get_range().start())
    });
    if expr_type.is_always_truthy() {
        context.add_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            call_expr.get_range(),
            t!("Unnecessary assert: this expression is always truthy"),
        );
    } else if expr_type.is_always_falsy() {
        if expr_type == LuaType::Nil && is_suppressed_missing_field(semantic_model, first_expr) {
            return;
        }
        context.add_diagnostic(
            DiagnosticCode::UnnecessaryAssert,
            call_expr.get_range(),
            t!("Impossible assert: this expression is always falsy; prefer `error()`"),
        );
    }
}

// A field suppressed by a source directive may be supplied at runtime.
// Disabling undefined-field in workspace settings does not opt into this.
fn is_suppressed_missing_field(model: &SemanticModel<'_>, mut expr: LuaExpr) -> bool {
    while let LuaExpr::ParenExpr(paren) = expr {
        let Some(inner) = paren.get_expr() else {
            return false;
        };
        expr = inner;
    }
    let LuaExpr::IndexExpr(index) = expr else {
        return false;
    };
    is_undefined_field_suppressed(model, &index) && is_missing_named_field(model, &index)
}

fn is_undefined_field_suppressed(model: &SemanticModel<'_>, index: &LuaIndexExpr) -> bool {
    let Some(range) = index.get_index_key().and_then(|key| key.get_range()) else {
        return false;
    };
    let code = DiagnosticCode::UndefinedField;
    model.file_facts().is_some_and(|facts| {
        // As in CheckContext, file-level enable wins over disable, but not a range.
        let file_disabled = facts.file_diagnostic_disabled.contains(&code)
            && !facts.file_diagnostic_enabled.contains(&code);
        file_disabled || facts.is_range_diagnostic_disabled(&code, &range)
    })
}

// Absence requires no declaration, structural field type or matching index signature.
fn is_missing_named_field(model: &SemanticModel<'_>, index: &LuaIndexExpr) -> bool {
    // Missing fields still have an access record, but no declaration ID.
    // If the owner cannot be resolved, keep the warning.
    let Some(member) = model.resolve_member(index) else {
        return false;
    };
    if member.member_id.is_some() {
        return false;
    }
    // Only static string keys qualify. Keep numeric and dynamic lookups unchanged.
    if !member.key.is_name() {
        return false;
    }
    let Some(prefix) = index.get_prefix_expr() else {
        return false;
    };
    let owner = model.type_of_expr(prefix.get_syntax_id());
    // Anonymous object fields can have a type without a declaration ID.
    if model.member_type(&owner, &member.key).is_some() {
        return false;
    }
    // Keep the warning if checking index signatures fails or finds a match.
    let Some(key_type) = member.key.to_index_type() else {
        return false;
    };
    model
        .applicable_index_infos(&owner, &key_type)
        .is_ok_and(|infos| infos.is_empty())
}

/// Literal annotations on declarations such as `---@type false` / `---@type 1` (the projection layer may fall back to base types).
fn doc_literal_type(semantic_model: &SemanticModel<'_>, expr: &LuaExpr) -> Option<LuaType> {
    let LuaExpr::NameExpr(name_expr) = expr else {
        return None;
    };
    let decl_id = semantic_model.resolve_name(name_expr.get_position())?;
    let facts = semantic_model.file_facts()?;
    let decl = facts.decl_by_id(&decl_id)?;
    let syntax = decl.doc_type_syntax?;
    let tree = semantic_model.syntax_tree()?;
    let node = syntax.to_node_from_root(&tree.get_red_root())?;
    let LuaDocType::Literal(literal) = LuaDocType::cast(node)? else {
        return None;
    };
    match literal.get_literal()? {
        LuaLiteralToken::Bool(bool_token) => Some(LuaType::BooleanConst(bool_token.is_true())),
        LuaLiteralToken::Number(number_token) => match number_token.get_number_value() {
            emmylua_parser::NumberResult::Int(i) => Some(LuaType::IntegerConst(i)),
            _ => Some(LuaType::Number),
        },
        LuaLiteralToken::String(string_token) => Some(LuaType::StringConst(
            smol_str::SmolStr::new(string_token.get_value()).into(),
        )),
        LuaLiteralToken::Nil(_) => Some(LuaType::Nil),
        _ => None,
    }
}
